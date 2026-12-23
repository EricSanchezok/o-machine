// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PhotoDisplayTest {
    @Test fun onlyMountedBlobDerivativesOfTheSamePairingSurviveAPathChange() {
        val tile = mapOf("generation" to "1", "kind" to "blob", "id" to "photo", "rendition" to "thumbnail")
        val next = "generation" to "2"
        assertTrue(canKeepDisplayedPhoto(tile, tile + ("thumbnailPolicy" to "cacheOnly")))
        assertFalse(canKeepDisplayedPhoto(tile, tile + next))
        for (rendition in listOf("thumbnail", "viewer")) {
            val before = tile + ("displayPairing" to "a") + ("rendition" to rendition)
            val after = before + next
            assertTrue(canKeepDisplayedPhoto(before, after))
            assertFalse(canKeepDisplayedPhoto(before, after + ("displayPairing" to "b")))
            assertFalse(canKeepDisplayedPhoto(before, after + ("id" to "other")))
            assertFalse(canKeepDisplayedPhoto(before, after + ("rendition" to "original")))
            assertFalse(canKeepDisplayedPhoto(before, null))
            val draft = before + ("kind" to "local")
            assertFalse(canKeepDisplayedPhoto(draft, draft + next))
        }
        val original = tile + ("displayPairing" to "a") + ("rendition" to "original")
        assertFalse(canKeepDisplayedPhoto(original, original + next))
    }
}
