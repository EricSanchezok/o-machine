// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation

private final class Vault: SecretVaultBridge, @unchecked Sendable {
    private let lock = NSLock()
    private var entries = [String: Data]()
    private var locked = true

    func read(account: String) throws -> Data? {
        try lock.withLock {
            if locked { throw VaultFailure.Locked }
            return entries[account]
        }
    }

    func unlock() { lock.withLock { locked = false } }

    func replace(account: String, secret: Data) throws {
        lock.withLock { entries[account] = secret }
    }

    func delete(account: String) throws {
        lock.withLock { entries[account] = nil }
    }

    var isEmpty: Bool { lock.withLock { entries.isEmpty } }
}

private final class Audio: AudioSink, @unchecked Sendable {
    private let lock = NSLock()
    private var effects = [VoiceEffect]()
    func dispatch(request: AudioRequest) { lock.withLock { effects.append(request.effect) } }

    func verify() {
        lock.withLock {
            precondition(effects.count == 2 && effects.last == .stopAudio)
            guard case .startCapture = effects[0] else { preconditionFailure("missing capture") }
        }
    }
}

@main
struct Smoke {
    static func main() async throws {
        // SQLite rejects symlinks in ancestors. Foundation can shorten /private/var to /var.
        guard let resolved = realpath(FileManager.default.temporaryDirectory.path, nil) else {
            throw CocoaError(.fileNoSuchFile)
        }
        defer { free(resolved) }
        let root = URL(fileURLWithPath: String(cString: resolved)).appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let paths = StorageDirectories(dataDirectory: root.appendingPathComponent("data").path,
                                       cacheDirectory: root.appendingPathComponent("cache").path,
                                       logDirectory: root.appendingPathComponent("log").path)
        let voice = VoiceCapabilities(microphonePermitted: true, allowBackgroundPlayback: false,
                                      recognition: .onDevice, playback: .unavailable)
        var host = HostState(application: .foreground, network: .online,
                             device: DeviceCapabilities(voice: voice, notificationsPermitted: false))
        let vault = Vault()
        let audio = Audio()
        let runtime = try await RoamieRuntimeHandle.open(directories: paths,
            vault: NativeSecretVault(bridge: vault), host: host, config: defaultRuntimeConfig(), audio: audio)
        let devices = try await runtime.pairings()
        precondition(devices.isEmpty && runtime.currentSession() == nil)
        let cursor = runtime.subscribe()
        let status = try await cursor.latest()
        precondition(status.version == nil && status.uploadRevision == "0")
        let waiting = Task { try await cursor.changed() }
        cursor.cancel()
        do {
            _ = try await waiting.value
            preconditionFailure("cancelled subscription returned a value")
        } catch BridgeError.Failed(let failure) {
            precondition(failure.code == .operationCancelled && failure.recovery == .ignore)
        }
        do {
            _ = try previewPairing(uri: "invalid", nowMs: 0)
            preconditionFailure("accepted invalid pairing")
        } catch BridgeError.Failed(let failure) {
            precondition(failure.code == .invalidPairingTicket && failure.recovery == .correctInput)
        }
        guard let uri = readLine() else { preconditionFailure("missing fixture") }
        let pairing = try await runtime.pair(uri: uri, platform: .ios, deviceLabel: nil)
        precondition(!vault.isEmpty)
        host.network = .offline
        try await runtime.updateHost(host: host)
        do {
            _ = try await runtime.activate(pairing: pairing)
            preconditionFailure("opened a locked vault")
        } catch BridgeError.Failed(let failure) {
            precondition(failure.code == .vaultLocked && failure.recovery == .unlockDevice)
        }
        vault.unlock()
        try await runtime.onUnlocked()
        guard let session = runtime.currentSession() else { preconditionFailure("lost selection") }
        try await session.voice(action: .start(mode: .pushToTalk, format: .dictation))
        let snapshot = try await session.snapshot()
        precondition(snapshot.version.sessionId == session.id() && snapshot.avatar == .listening)
        try await session.voice(action: .interrupt)
        audio.verify()
        try await verifyOfflineMessage(runtime: runtime, pairing: pairing, session: session)
        host.network = .online
        try await runtime.updateHost(host: host)
        try await verifySessionCancellation(runtime: runtime)
        let removal = try await runtime.removePairing(pairing: pairing)
        precondition(removal == .complete && vault.isEmpty)
        try await runtime.shutdown()
        try await runtime.shutdown()
        print("Swift native bridge passed")
    }

    private static func verifySessionCancellation(runtime: RoamieRuntimeHandle) async throws {
        let updates = runtime.subscribe()
        defer { updates.cancel() }
        var status = try await updates.latest()
        while status.history?.synchronization != .current {
            precondition(status.lastError == nil)
            status = try await updates.changed()
        }
        guard let session = runtime.currentSession() else { preconditionFailure("missing session") }
        let retiredPhoto = MediaCancellation()
        retiredPhoto.cancel()
        do {
            let photo = "sha256:" + String(repeating: "0", count: 64)
            _ = try await session.visiblePhotoThumbnail(blobId: photo, cancellation: retiredPhoto)
            preconditionFailure("a cancelled thumbnail request should not reach the gateway")
        } catch BridgeError.Failed(let failure) {
            precondition(failure.code == .operationCancelled)
        }
        let bot = try await session.spawnBot(name: "files", role: "review")
        let thread = try await session.openBot(botId: bot.botId)
        let observer = thread.subscribe()
        thread.leave()
        thread.leave()
        do {
            _ = try await observer.latest()
            preconditionFailure("observer survived view exit")
        } catch BridgeError.Failed(let failure) {
            precondition(failure.code == .operationCancelled)
        }
    }

    private static func verifyOfflineMessage(
        runtime: RoamieRuntimeHandle, pairing: PairingHandle, session: SessionHandle
    ) async throws {
        let messageId = "340282366920938463463374607431768211455"
        let draft = MessageDraft(text: "离线 👋", attachments: [])
        let input = SendMessageInput(priority: .high, localMessageId: messageId, draft: draft, replyTo: nil)
        let receipt = try await session.enqueue(input: input, media: [])
        precondition(receipt.localMessageId == messageId && receipt.sessionId == session.id())
        let chat = try await session.snapshot().chat
        precondition(chat.rows.first?.content == .pending(localMessageId: messageId))
        precondition(chat.outbox.first?.content == draft)
        do {
            _ = try await runtime.removePairing(pairing: pairing)
            preconditionFailure("removed a pairing with pending delivery")
        } catch BridgeError.Failed(let failure) {
            precondition(failure.code == .pendingDeliveries && failure.pendingDeliveries == 1)
        }
        try await session.discardUnsent(localMessageId: messageId)
    }
}
