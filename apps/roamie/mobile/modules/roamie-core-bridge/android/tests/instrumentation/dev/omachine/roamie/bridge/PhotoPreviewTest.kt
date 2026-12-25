// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Color
import android.graphics.Matrix
import android.net.Uri
import androidx.exifinterface.media.ExifInterface
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import java.util.UUID
import kotlinx.coroutines.runBlocking
import uniffi.o_machine_roamie_ffi.FileExport
import uniffi.o_machine_roamie_ffi.fileExport
import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

/** Exercise the platform decoders and storage checks in the test application's cache. */
class PhotoPreviewTest {
    private val context = InstrumentationRegistry.getInstrumentation().targetContext
    private val root = File(context.cacheDir, UUID.randomUUID().toString()).apply { mkdirs() }

    @After fun cleanup() {
        root.deleteRecursively()
    }

    @Test fun nativeExportRulesStayAlignedWithThePackagedLibrary() {
        val pdf = fileExport(" Application/PDF ; charset=utf-8", "PDF 文档") as FileExport.UseType
        assertEquals("PDF 文档.pdf", exportLabel("PDF 文档", pdf.suffix))
        assertEquals(FileExport.UseType("text/plain", "txt"), fileExport("text/plain", "notes.html"))
        assertEquals(FileExport.UseType("application/octet-stream", "bin"), fileExport("application/octet-stream", "run.sh"))
        assertEquals(FileExport.InspectImage, fileExport(" Image/Heif ", "photo.heic"))
        assertEquals(null, fileExport("text/plain", mediaDisplayName("file.A\u202epK ")))
    }

    private fun picture(name: String, width: Int, height: Int, format: Bitmap.CompressFormat): File {
        val file = File(root, name)
        val bitmap = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888)
        try {
            file.outputStream().use { assertTrue(bitmap.compress(format, 90, it)) }
        } finally {
            bitmap.recycle()
        }
        return file
    }

    private inline fun rejected(action: () -> Unit) {
        try {
            action()
            fail("Unexpected attachment acceptance")
        } catch (_: HostFailure) {
            // A host failure is mapped to an actionable, localized category.
        }
    }

    @Test fun cameraUsesPrivateBytesForDraftThumbnailAndOriginalSend() = runBlocking {
        val media = PrivateMedia(context)
        val fixtures = InstrumentationRegistry.getInstrumentation().context.assets
        for ((name, mime, width) in listOf(
            Triple("photo.heic", "image/heic", 384),
            Triple("alpha.avif", "image/avif", 64),
        )) {
            val bytes = fixtures.open(name).use { it.readBytes() }
            val capture = File(root, "camera.jpg").apply { writeBytes(bytes) }
            val imported = media.importCamera(capture)
            val id = imported.getValue("id") as String
            try {
                capture.writeBytes(byteArrayOf(0))
                assertEquals(mime, imported["mime"])
                assertEquals("photo." + name.substringAfterLast('.'), imported["name"])
                assertEquals(false, imported["photo"])
                val preview = requireNotNull(media.thumbnail(id))
                val image = requireNotNull(BitmapFactory.decodeByteArray(preview, 0, preview.size))
                assertEquals(width, image.width)
                image.recycle()
                for (original in listOf(false, true)) {
                    val staged = media.stage(listOf(id), "1", original).single()
                    assertEquals(mime, staged.mime)
                    assertArrayEquals(bytes, staged.content)
                }
            } finally {
                media.release(id)
            }
        }
    }

    @Test fun originalsStayViewableAndKeepTheirEncodingAcrossAndroidVersions() = runBlocking {
        for ((name, mime, width) in listOf(
            Triple("photo.heic", "image/heic", 640),
            Triple("alpha.avif", "image/avif", 64),
        )) {
            val content = context.assets.open(name).use { it.readBytes() }
            val input = File(root, "picked.tmp").apply { writeBytes(content) }
            val verified = OriginalFile(input, "image/jpeg").prepareImage(requireImage = true)
            assertEquals(mime, verified.mime)
            assertEquals(name.substringAfterLast('.'), verified.file.extension)
            assertArrayEquals(content, verified.file.readBytes())
            val image = verified.decode()
            try {
                assertEquals(width, image.width)
                assertTrue(Color.red(image.getPixel(width / 4, 8)) > 200)
            } finally {
                image.recycle()
            }
        }
    }

    @Test fun previewUsesDecodedTypeAndKeepsOriginalExportBytes() = runBlocking {
        val source = picture("camera.jpg", 4096, 32, Bitmap.CompressFormat.PNG)
        val original = source.readBytes()
        val verified = OriginalFile(source, "image/jpeg").prepareImage(requireImage = true)
        assertEquals("image/png", verified.mime)
        assertEquals("png", verified.file.extension)
        assertFalse(source.exists())
        val image = verified.decode()
        assertEquals(2048, image.width)
        assertEquals(16, image.height)
        assertArrayEquals(original, verified.file.readBytes())
    }

    @Test fun displayFollowsCameraOrientation() = runBlocking {
        val source = picture("camera.jpg", 16, 48, Bitmap.CompressFormat.JPEG)
        ExifInterface(source.path).apply {
            setAttribute(ExifInterface.TAG_ORIENTATION, ExifInterface.ORIENTATION_ROTATE_90.toString())
            saveAttributes()
        }
        val image = OriginalFile(source, "image/jpeg").prepareImage(requireImage = true).decode()
        try {
            assertEquals(48, image.width)
            assertEquals(16, image.height)
        } finally {
            image.recycle()
        }
    }

    @Test fun orientationReleasesOnlyTheIntermediateBitmap() {
        val camera = picture("camera.jpg", 32, 64, Bitmap.CompressFormat.JPEG)
        val source = requireNotNull(BitmapFactory.decodeFile(camera.path))
        val unchanged = orientPreview(source, Matrix())
        assertFalse(unchanged.isRecycled)
        assertTrue(unchanged === source)
        val rotated = orientPreview(unchanged, Matrix().apply { setRotate(90f) })
        try {
            assertTrue(source.isRecycled)
            assertFalse(rotated.isRecycled)
            assertEquals(64, rotated.width)
            assertEquals(32, rotated.height)
        } finally {
            rotated.recycle()
        }
    }

    @Test fun failedOrientationReleasesTheSource() {
        val source = Bitmap.createBitmap(32, 64, Bitmap.Config.ARGB_8888)
        try {
            orientPreview(source, Matrix().apply { setScale(0f, 0f) })
            fail("A zero-size output should be rejected")
        } catch (_: IllegalArgumentException) {
            assertTrue(source.isRecycled)
        }
    }

    @Test fun reflectedCameraImagePreservesCornerOrderAndExportBytes() = runBlocking {
        val source = File(root, "mirrored.jpg")
        val bitmap = Bitmap.createBitmap(32, 64, Bitmap.Config.ARGB_8888)
        try {
            bitmap.eraseColor(Color.BLACK)
            for (y in 0 until 32) {
                for (x in 0 until 16) bitmap.setPixel(x, y, Color.WHITE)
            }
            source.outputStream().use { assertTrue(bitmap.compress(Bitmap.CompressFormat.JPEG, 95, it)) }
        } finally {
            bitmap.recycle()
        }
        ExifInterface(source.path).apply {
            setAttribute(ExifInterface.TAG_ORIENTATION, ExifInterface.ORIENTATION_TRANSVERSE.toString())
            saveAttributes()
        }
        val original = source.readBytes()
        val preview = OriginalFile(source, "image/jpeg").prepareImage(requireImage = true)
        val image = preview.decode()
        try {
            assertEquals(64, image.width)
            assertEquals(32, image.height)
            assertTrue(Color.red(image.getPixel(48, 24)) > 230)
            assertTrue(Color.red(image.getPixel(16, 8)) < 25)
            assertArrayEquals(original, preview.file.readBytes())
        } finally {
            image.recycle()
        }
    }

    @Test fun malformedAndOversizedInputsCannotBecomePreviewImages() = runBlocking {
        val invalid = File(root, "claim.png").apply { writeText("This is not an image") }
        rejected { OriginalFile(invalid, "image/png").prepareImage(requireImage = true) }
        val tooWide = picture("line.png", 65537, 1, Bitmap.CompressFormat.PNG)
        rejected { OriginalFile(tooWide, "image/png").prepareImage(requireImage = true) }
        val tiny = picture("tiny.png", 1, 1, Bitmap.CompressFormat.PNG)
        rejected { OriginalFile(tiny, "application/octet-stream").prepareImage(requireImage = true) }
    }

    @Test fun anUndecodableOriginalKeepsItsBytesWithoutAcquiringAnImageType() = runBlocking {
        val content = "unsupported content".toByteArray()
        val source = File(root, "claimed.heic").apply { writeBytes(content) }
        val original = OriginalFile(source, "Image/HEIC").prepareImage(requireImage = false)
        assertEquals("application/octet-stream", original.mime)
        assertEquals("bin", original.file.extension)
        assertArrayEquals(content, original.file.readBytes())
        rejected { original.decode() }

        val oversized = File(root, "large.heic").apply { writeBytes(content) }
        java.io.RandomAccessFile(oversized, "rw").use { it.setLength(MAX_LOCAL_PHOTO_BYTES + 1L) }
        val large = OriginalFile(oversized, "image/heic").prepareImage(requireImage = false)
        assertEquals(MAX_LOCAL_PHOTO_BYTES + 1L, large.file.length())
        assertEquals("bin", large.file.extension)
    }

    @Test fun saveRequiresAnExternalDocumentWithWritePermission() = runBlocking {
        val source = picture("source.png", 4, 4, Bitmap.CompressFormat.PNG)
        val photo = OriginalFile(source, "image/png").prepareImage(requireImage = true)
        val existing = File(root, "existing.txt").apply { writeText("Keep this file") }
        rejected { photo.save(context, Uri.fromFile(existing)) }
        rejected { photo.save(context, Uri.parse("content://${context.packageName}.media/existing")) }
        assertEquals("Keep this file", existing.readText())
    }
}
