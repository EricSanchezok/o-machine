// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import javax.crypto.Cipher
import javax.crypto.SecretKey
import javax.crypto.spec.GCMParameterSpec
import uniffi.o_machine_roamie_ffi.VaultFailure

/// The account and format version are authenticated together with the encrypted bytes.
internal object CredentialEnvelope {
    private const val VERSION: Byte = 1
    private const val IV_BYTES = 12
    private const val TAG_BYTES = 16
    private const val HEADER_BYTES = 1 + IV_BYTES
    private const val MAX_SECRET_BYTES = 64 * 1024
    const val MAX_ENVELOPE_BYTES = MAX_SECRET_BYTES + HEADER_BYTES + TAG_BYTES.toLong()

    fun seal(account: String, secret: ByteArray, key: SecretKey): ByteArray {
        if (secret.size !in 1..MAX_SECRET_BYTES) throw VaultFailure.InvalidCredential()
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, key)
        if (cipher.iv.size != IV_BYTES) throw VaultFailure.Unavailable()
        cipher.updateAAD(associatedData(account))
        return byteArrayOf(VERSION) + cipher.iv + cipher.doFinal(secret)
    }

    fun open(account: String, bytes: ByteArray, key: SecretKey): ByteArray {
        if (bytes.size <= HEADER_BYTES + TAG_BYTES || bytes.size > MAX_ENVELOPE_BYTES || bytes[0] != VERSION) {
            throw VaultFailure.InvalidCredential()
        }
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.DECRYPT_MODE, key, GCMParameterSpec(TAG_BYTES * 8, bytes, 1, IV_BYTES))
        cipher.updateAAD(associatedData(account))
        return cipher.doFinal(bytes, HEADER_BYTES, bytes.size - HEADER_BYTES)
    }

    private fun associatedData(account: String) = byteArrayOf(VERSION) + account.toByteArray(Charsets.UTF_8)
}
