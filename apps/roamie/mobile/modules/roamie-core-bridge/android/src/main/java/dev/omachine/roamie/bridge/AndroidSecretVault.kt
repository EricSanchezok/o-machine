// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.content.Context
import android.os.Build
import android.os.UserManager
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyPermanentlyInvalidatedException
import android.security.keystore.KeyProperties
import android.security.keystore.UserNotAuthenticatedException
import android.system.ErrnoException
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

// API 23+. Rust serializes replacement and retirement. Reads can overlap either operation.
internal class AndroidSecretVault(context: Context) : SecretVaultBridge {
    private val application = context.applicationContext ?: context
    private val credentials = CredentialDirectory(
        userUnlocked = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N) {
            {
                application.getSystemService(UserManager::class.java)?.isUserUnlocked
                    ?: throw VaultFailure.Unavailable()
            }
        } else null,
        noBackupFiles = {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.N && application.isDeviceProtectedStorage) {
                throw VaultFailure.Unavailable()
            }
            application.noBackupFilesDir
        }
    )
    private val accountPattern = Regex("roamie-v1-[a-f0-9]{32}-(bearer|push)")

    override fun read(account: String): ByteArray? = withSlot(account) { file, keys ->
        val size = try {
            val status = Os.lstat(file.path)
            if (!OsConstants.S_ISREG(status.st_mode)) throw VaultFailure.InvalidCredential()
            status.st_size
        } catch (error: ErrnoException) {
            if (error.errno == OsConstants.ENOENT) return@withSlot null
            throw error
        }
        val key = keys.getKey(account, null) as? SecretKey ?: throw VaultFailure.InvalidCredential()
        if (size !in 1L..CredentialEnvelope.MAX_ENVELOPE_BYTES) {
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
                val directory = file.parentFile ?: throw VaultFailure.Unavailable()
                val pending = File(directory, "$account.pending")
                // A previous interruption may have left a temporary file. Never follow it.
                pending.delete()
                if (!pending.createNewFile()) throw VaultFailure.Unavailable()
                try {
                    FileOutputStream(pending).use {
                        Os.fchmod(it.fd, OsConstants.S_IRUSR or OsConstants.S_IWUSR)
                        it.write(encrypted)
                        it.fd.sync()
                    }
                    Os.rename(pending.path, file.path)
                    syncDirectory(directory)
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
            val directory = file.parentFile ?: throw VaultFailure.Unavailable()
            if (keys.containsAlias(account)) keys.deleteEntry(account)
            for (entry in listOf(file, File(directory, "$account.pending"))) {
                if (entry.exists() && !entry.delete() && entry.exists()) throw VaultFailure.Unavailable()
            }
            syncDirectory(directory)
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

    private fun syncDirectory(directory: File) {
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
            val directory = credentials.resolve()
            if (!directory.isDirectory && !directory.mkdirs() && !directory.isDirectory) {
                throw VaultFailure.Unavailable()
            }
            if (!OsConstants.S_ISDIR(Os.lstat(directory.path).st_mode)) throw VaultFailure.Unavailable()
            Os.chmod(directory.path, OsConstants.S_IRWXU)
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
