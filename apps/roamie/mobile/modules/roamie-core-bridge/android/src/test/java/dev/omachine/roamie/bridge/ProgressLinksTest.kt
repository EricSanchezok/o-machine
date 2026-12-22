// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertNull

class ProgressLinksTest {
    @Test fun onlyCanonicalLocalReferencesCanReachTheResolver() {
        val id = "0123456789abcdef".repeat(2)
        val link = "roamie://progress/$id"
        assertEquals(id, ProgressLinks.parse(link))
        for (value in listOf(null, id, link.uppercase(), "$link/", "$link?value=x", "${link}a",
            link.dropLast(1), "roamie://progress/${"g".repeat(32)}", "roamie://notification/$id")) {
            assertNull(ProgressLinks.parse(value))
        }
    }
}
