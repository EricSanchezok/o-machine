// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.graphics.Bitmap
import android.media.ExifInterface
import android.net.Uri
import androidx.test.platform.app.InstrumentationRegistry
import java.io.File
import java.util.UUID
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

    private fun rejected(action: () -> Unit) {
        try {
            action()
            fail("Unexpected attachment acceptance")
        } catch (_: HostFailure) {
            // A host failure is mapped to an actionable, localized category.
        }
    }

    @Test fun previewUsesDecodedTypeAndKeepsOriginalExportBytes() {
        val source = picture("camera.jpg", 4096, 32, Bitmap.CompressFormat.PNG)
        val original = source.readBytes()
        val verified = PreviewFile(source, "image/jpeg").verifyImage()
        assertEquals("image/png", verified.mime)
        assertEquals("png", verified.file.extension)
        assertFalse(source.exists())
        val image = verified.decode()
        assertEquals(2048, image.width)
        assertEquals(16, image.height)
        assertArrayEquals(original, verified.file.readBytes())
    }

    @Test fun displayFollowsCameraOrientation() {
        val source = picture("camera.jpg", 16, 48, Bitmap.CompressFormat.JPEG)
        ExifInterface(source.path).apply {
            setAttribute(ExifInterface.TAG_ORIENTATION, ExifInterface.ORIENTATION_ROTATE_90.toString())
            saveAttributes()
        }
        val image = PreviewFile(source, "image/jpeg").verifyImage().decode()
        assertEquals(48, image.width)
        assertEquals(16, image.height)
    }

    @Test fun malformedAndOversizedInputsCannotBecomePreviewImages() {
        val invalid = File(root, "claim.png").apply { writeText("This is not an image") }
        rejected { PreviewFile(invalid, "image/png").verifyImage() }
        val tooWide = picture("line.png", 65537, 1, Bitmap.CompressFormat.PNG)
        rejected { PreviewFile(tooWide, "image/png").verifyImage() }
        val tiny = picture("tiny.png", 1, 1, Bitmap.CompressFormat.PNG)
        rejected { PreviewFile(tiny, "application/octet-stream").verifyImage() }
    }

    @Test fun saveRequiresAnExternalDocumentWithWritePermission() {
        val source = picture("source.png", 4, 4, Bitmap.CompressFormat.PNG)
        val photo = PreviewFile(source, "image/png").verifyImage()
        val existing = File(root, "existing.txt").apply { writeText("Keep this file") }
        rejected { photo.save(context, Uri.fromFile(existing)) }
        rejected { photo.save(context, Uri.parse("content://${context.packageName}.media/existing")) }
        assertEquals("Keep this file", existing.readText())
    }
}
