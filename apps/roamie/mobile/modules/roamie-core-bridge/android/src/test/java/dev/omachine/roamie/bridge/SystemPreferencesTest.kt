// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import kotlin.test.Test
import kotlin.test.assertEquals

class SystemPreferencesTest {
    @Test fun systemSurfacesFollowTheSameLanguageOrderAsTheApp() {
        val fixture = checkNotNull(javaClass.getResourceAsStream("/languages.tsv"))
        val cases = fixture.bufferedReader().use { it.readLines().drop(1) }
        check(cases.isNotEmpty())
        for (row in cases) {
            val (preference, tags, expected) = row.split('\t')
            assertEquals(expected == "zh-Hans", prefersSimplifiedChinese(preference, tags.split(',')), row)
        }
    }
}
