// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Test
import uniffi.o_machine_roamie_ffi.VaultFailure

class CredentialDirectoryTest {
    @Test
    fun firstUnlockGatesEveryLookupIncludingTheFirstOne() {
        var unlocked = false
        var lookups = 0
        val directory = CredentialDirectory({ unlocked }) {
            lookups++
            File("private")
        }
        assertThrows(VaultFailure.Locked::class.java) { directory.resolve() }
        assertEquals(0, lookups)
        unlocked = true
        assertEquals(File("private/roamie-credentials"), directory.resolve())
        unlocked = false
        assertThrows(VaultFailure.Locked::class.java) { directory.resolve() }
        assertEquals(1, lookups)
    }

    @Test
    fun preDirectBootDevicesResolveThePrivateRootWithoutAUserManager() {
        val directory = CredentialDirectory(null) { File("private") }
        assertEquals(File("private/roamie-credentials"), directory.resolve())
    }
}
