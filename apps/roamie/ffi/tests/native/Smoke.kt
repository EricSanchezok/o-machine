// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import dev.omachine.roamie.bridge.withMediaCancellation
import java.nio.file.Files
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import uniffi.o_machine_roamie_ffi.*

private object Vault : SecretVaultBridge {
    private val entries = ConcurrentHashMap<String, ByteArray>()
    @Volatile var locked = true
    val isEmpty get() = entries.isEmpty()

    override fun read(account: String): ByteArray? {
        if (locked) throw VaultFailure.Locked()
        return entries[account]
    }
    override fun replace(account: String, secret: ByteArray) { entries[account] = secret }
    override fun delete(account: String) { entries.remove(account) }
}

private object Audio : AudioSink {
    val effects = ConcurrentLinkedQueue<VoiceEffect>()
    override fun dispatch(request: AudioRequest) { effects.add(request.effect) }
}

private suspend fun awaitCurrentHistory(runtime: RoamieRuntimeHandle) {
    runtime.subscribe().use { updates ->
        var status = updates.latest()
        while (status.history?.synchronization != SynchronizationState.CURRENT) {
            check(status.lastError == null)
            status = updates.changed()
        }
    }
}

private suspend fun verifyMedia(runtime: RoamieRuntimeHandle, pairing: PairingHandle) {
    awaitCurrentHistory(runtime)
    checkNotNull(runtime.currentSession()).use { session ->
        val bot = session.spawnBot("files", "review")
        val blob = session.openBot(bot.botId).use { thread ->
            val reader = object : MediaReader {
                private var remaining = byteArrayOf(1, 2, 3)
                override fun read(maxBytes: UInt): ByteArray {
                    val count = minOf(remaining.size, maxBytes.toInt())
                    return remaining.copyOf(count).also { remaining = remaining.copyOfRange(count, remaining.size) }
                }
            }
            try {
                MediaCancellation().use { thread.uploadAttachment("audio/test", null, 3uL, reader, it) }
            } finally {
                thread.leave()
            }
        }
        val thumbnail = withMediaCancellation { token -> session.visiblePhotoThumbnail(blob.blobId, token) }
        check(thumbnail == null) { "An audio attachment cannot have a photo preview" }
        session.mediaLink(blob.blobId, BlobDisposition.INLINE, null).use { link ->
            check(link.currentUrl().isNotEmpty())
            check(link.metadata().expiresAtMs == link.expiresAtMs())
            link.cancel()
            val error = runCatching { link.metadata() }.exceptionOrNull() as BridgeException.Failed
            check(error.failure.code == FailureCode.OPERATION_CANCELLED)
        }
        verifyWriterCapacity(runtime, pairing, session, blob.blobId)
    }
}

// The JVM keeps executing a write after its async waiter has been cancelled.
// Replacing the session must not grant another set of blocked native callbacks.
private suspend fun verifyWriterCapacity(
    runtime: RoamieRuntimeHandle, pairing: PairingHandle, session: SessionHandle, blobId: String
) {
    val release = CountDownLatch(1)
    val finished = try {
        val writes = List(4) { cancelDuringWrite(session, blobId, release) }
        session.end()
        runtime.activate(pairing).use { next ->
            awaitCurrentHistory(runtime)
            check(next.id() != session.id())
            val writer = object : MediaWriter {
                override fun write(offset: ULong, totalBytes: ULong, bytes: ByteArray) = Unit
            }
            MediaCancellation().use { token ->
                val error = runCatching { next.streamMedia(blobId, writer, token) }.exceptionOrNull()
                check((error as BridgeException.Failed).failure.code == FailureCode.AT_CAPACITY)
            }
        }
        writes
    } finally {
        release.countDown()
    }
    finished.forEach { it.await() }
}

private suspend fun cancelDuringWrite(
    session: SessionHandle, blobId: String, release: CountDownLatch
) = coroutineScope {
    val entered = CompletableDeferred<Unit>()
    val finished = CompletableDeferred<Unit>()
    val writer = object : MediaWriter {
        override fun write(offset: ULong, totalBytes: ULong, bytes: ByteArray) {
            entered.complete(Unit)
            release.await(10, TimeUnit.SECONDS)
            finished.complete(Unit)
        }
    }
    // Keep polling inside the child as a native transfer can do. Cancelling
    // the caller must retire Rust even before the blocked writer returns.
    val failure = CompletableDeferred<Throwable?>()
    val download = launch {
        withMediaCancellation { token ->
            withContext(NonCancellable) {
                failure.complete(runCatching { session.streamMedia(blobId, writer, token) }.exceptionOrNull())
            }
        }
    }
    withTimeout(5000) { entered.await() }
    download.cancel()
    val error = withTimeout(5000) { failure.await() } as BridgeException.Failed
    check(error.failure.code == FailureCode.OPERATION_CANCELLED && !finished.isCompleted)
    download.join()
    finished
}

private suspend fun verifyOfflineMessage(
    runtime: RoamieRuntimeHandle, pairing: PairingHandle, session: SessionHandle
) {
    val messageId = "340282366920938463463374607431768211455"
    val draft = MessageDraft("离线 👋", emptyList())
    val input = SendMessageInput(Priority.HIGH, messageId, draft, null)
    val receipt = session.enqueue(input, emptyList())
    check(receipt.localMessageId == messageId && receipt.sessionId == session.id())
    val chat = session.snapshot().chat
    check(chat.rows.single().content == RowContent.Pending(messageId))
    check(chat.outbox.single().content == draft)
    val blocked = runCatching { runtime.removePairing(pairing) }.exceptionOrNull() as BridgeException.Failed
    check(blocked.failure.code == FailureCode.PENDING_DELIVERIES && blocked.failure.pendingDeliveries == 1uL)
    session.discardUnsent(messageId)
}

fun main() = runBlocking {
    check(fileExport("application/pdf", "PDF 文档") == FileExport.UseType("application/pdf", "pdf"))
    check(fileExport("text/plain", "install.sh") == FileExport.UseType("text/plain", "txt"))
    check(fileExport(" Image/Heif ; quality=1", "test") == FileExport.InspectImage)
    check(fileExport("text/plain", "file.Apk") == null)
    verifyApplicationLifetime()
    val root = Files.createTempDirectory("roamie-bridge").toRealPath()
    try {
        val paths = StorageDirectories(root.resolve("data").toString(), root.resolve("cache").toString(),
            root.resolve("log").toString())
        val voice = VoiceCapabilities(true, false, SpeechAvailability.ON_DEVICE, SpeechAvailability.UNAVAILABLE)
        val host = HostState(ApplicationState.FOREGROUND, NetworkState.ONLINE, DeviceCapabilities(voice, false))
        NativeSecretVault(Vault).use { vault ->
            RoamieRuntimeHandle.open(paths, vault, host, defaultRuntimeConfig(), Audio).use { runtime ->
                check(runtime.pairings().isEmpty() && runtime.currentSession() == null)
                runtime.subscribe().use { cursor ->
                    val status = cursor.latest()
                    check(status.version == null && status.uploadRevision == "0")
                    val waiting = async { runCatching { cursor.changed() }.exceptionOrNull() }
                    cursor.cancel()
                    val error = waiting.await() as BridgeException.Failed
                    check(error.failure.code == FailureCode.OPERATION_CANCELLED)
                    check(error.failure.recovery == RecoveryAction.IGNORE)
                }
                val invalid = runCatching { previewPairing("invalid", 0L) }.exceptionOrNull() as BridgeException.Failed
                check(invalid.failure.code == FailureCode.INVALID_PAIRING_TICKET)
                check(invalid.failure.recovery == RecoveryAction.CORRECT_INPUT)
                val uri = checkNotNull(readlnOrNull())
                runtime.pair(uri, MobilePlatform.ANDROID, null).use { pairing ->
                    check(!Vault.isEmpty)
                    runtime.updateHost(host.copy(network = NetworkState.OFFLINE))
                    val locked = runCatching { runtime.activate(pairing) }.exceptionOrNull() as BridgeException.Failed
                    check(locked.failure.code == FailureCode.VAULT_LOCKED)
                    check(locked.failure.recovery == RecoveryAction.UNLOCK_DEVICE)
                    Vault.locked = false
                    runtime.onUnlocked()
                    checkNotNull(runtime.currentSession()).use { session ->
                        session.voice(VoiceAction.Start(VoiceInteractionMode.PUSH_TO_TALK, VoiceInputFormat.DICTATION))
                        val snapshot = session.snapshot()
                        check(snapshot.version.sessionId == session.id() && snapshot.avatar == AvatarIntent.LISTENING)
                        session.voice(VoiceAction.Interrupt)
                        check(Audio.effects.poll() is VoiceEffect.StartCapture)
                        check(Audio.effects.poll() == VoiceEffect.StopAudio && Audio.effects.isEmpty())
                        verifyOfflineMessage(runtime, pairing, session)
                    }
                    runtime.updateHost(host)
                    verifyMedia(runtime, pairing)
                    check(runtime.removePairing(pairing) == RemovalStatus.Complete && Vault.isEmpty)
                }
                runtime.shutdown()
                runtime.shutdown()
            }
        }
        println("Kotlin native bridge passed")
    } finally {
        root.toFile().deleteRecursively()
    }
}
