// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.security.keystore.UserNotAuthenticatedException
import android.system.Os
import android.system.OsConstants
import java.io.File
import java.io.FileOutputStream
import java.security.KeyStore
import javax.crypto.AEADBadTagException
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import uniffi.o_machine_roamie_ffi.SecretVaultBridge
import uniffi.o_machine_roamie_ffi.VaultFailure

/// API 23+. The Rust storage owner serializes active slot operations across processes.
internal class AndroidSecretVault(context: Context) : SecretVaultBridge {
    private val directory = File(context.noBackupFilesDir, "roamie-credentials")
    private val accountPattern = Regex("roamie-v1-[a-f0-9]{32}-(bearer|push)")

    override fun read(account: String): ByteArray? = withSlot(account) { file, keys ->
        if (!file.exists()) return@withSlot null
        val key = keys.getKey(account, null) as? SecretKey ?: throw VaultFailure.InvalidCredential()
        if (file.length() !in 1L..CredentialEnvelope.MAX_ENVELOPE_BYTES) {
            throw VaultFailure.InvalidCredential()
        }
        CredentialEnvelope.open(account, file.readBytes(), key)
    }

    override fun replace(account: String, secret: ByteArray) {
        try {
            withSlot(account) { file, keys ->
                val key = when {
                    keys.containsAlias(account) -> keys.getKey(account, null) as? SecretKey
                        ?: throw VaultFailure.InvalidCredential()
                    file.exists() -> throw VaultFailure.InvalidCredential()
                    else -> createKey(account)
                }
                val encrypted = CredentialEnvelope.seal(account, secret, key)
                // A previous value stays readable until the encrypted replacement is durable.
                val pending = File(directory, "$account.pending")
                try {
                    FileOutputStream(pending).use {
                        it.write(encrypted)
                        it.fd.sync()
                    }
                    Os.rename(pending.path, file.path)
                    syncDirectory()
                } finally {
                    pending.delete()
                }
            }
        } finally {
            secret.fill(0)
        }
    }

    override fun delete(account: String) {
        withSlot(account) { file, keys ->
            if (keys.containsAlias(account)) keys.deleteEntry(account)
            for (entry in listOf(file, File(directory, "$account.pending"))) {
                if (entry.exists() && !entry.delete() && entry.exists()) throw VaultFailure.Unavailable()
            }
            syncDirectory()
        }
    }

    private fun createKey(account: String): SecretKey {
        val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
        val purposes = KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT
        generator.init(
            KeyGenParameterSpec.Builder(account, purposes)
                .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                .setRandomizedEncryptionRequired(true)
                .setKeySize(256)
                .build()
        )
        return generator.generateKey()
    }

    private fun syncDirectory() {
        val descriptor = Os.open(directory.path, OsConstants.O_RDONLY, 0)
        try {
            Os.fsync(descriptor)
        } finally {
            Os.close(descriptor)
        }
    }

    private inline fun <T> withSlot(account: String, action: (File, KeyStore) -> T): T {
        if (!accountPattern.matches(account)) throw VaultFailure.InvalidCredential()
        try {
            if (!directory.isDirectory && !directory.mkdirs() && !directory.isDirectory) {
                throw VaultFailure.Unavailable()
            }
            val keys = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
            return action(File(directory, account), keys)
        } catch (failure: VaultFailure) {
            throw failure
        } catch (_: UserNotAuthenticatedException) {
            throw VaultFailure.Locked()
        } catch (_: KeyPermanentlyInvalidatedException) {
            throw VaultFailure.InvalidCredential()
        } catch (_: AEADBadTagException) {
            throw VaultFailure.InvalidCredential()
        } catch (_: Exception) {
            throw VaultFailure.Unavailable()
        }
    }
}
