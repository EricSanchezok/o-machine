// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import javax.crypto.AEADBadTagException
import javax.crypto.KeyGenerator
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Test
import uniffi.o_machine_roamie_ffi.VaultFailure

class CredentialEnvelopeTest {
    @Test
    fun roundTripUsesFreshNoncesAndBindsTheAccount() {
        val key = KeyGenerator.getInstance("AES").apply { init(256) }.generateKey()
        val secret = byteArrayOf(0, 1, 2, -1)
        val encrypted = CredentialEnvelope.seal("first", secret, key)
        assertArrayEquals(secret, CredentialEnvelope.open("first", encrypted, key))
        assertFalse(encrypted.contentEquals(CredentialEnvelope.seal("first", secret, key)))
        assertThrows(AEADBadTagException::class.java) {
            CredentialEnvelope.open("another", encrypted, key)
        }
    }

    @Test
    fun incompleteOrUnknownEnvelopesFailClosed() {
        val key = KeyGenerator.getInstance("AES").generateKey()
        val encrypted = CredentialEnvelope.seal("first", byteArrayOf(1), key)
        assertThrows(VaultFailure.InvalidCredential::class.java) {
            CredentialEnvelope.open("first", encrypted.copyOf(5), key)
        }
        encrypted[0] = 2
        assertThrows(VaultFailure.InvalidCredential::class.java) {
            CredentialEnvelope.open("first", encrypted, key)
        }
    }
}
