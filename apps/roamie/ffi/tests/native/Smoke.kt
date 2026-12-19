// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import java.nio.file.Files
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ConcurrentLinkedQueue
import kotlinx.coroutines.async
import kotlinx.coroutines.runBlocking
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
