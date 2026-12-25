// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import o_machine_roamie_ffi

private final class SilentAudio: AudioSink {
    func dispatch(request: AudioRequest) throws {
        guard request.effect == .stopAudio else { throw AudioFailure.Unavailable }
    }
}

private final class IdleLocationSensor: LocationSensor {
    func waitInteractive() async -> Bool { true }
    func observe(purpose: LocationPurpose) async -> LocationReading? { nil }
}

@main
@MainActor
struct RuntimeProbe {
    static func main() async {
        do { try await run() }
        catch {
            print("Swift host failure", HostFailure.code(for: error))
            exit(1)
        }
    }

    private static func interruptedStartup(root: URL, state: HostState, audio: SilentAudio) async throws {
        for _ in 0..<5 {
            let directory = root.appendingPathComponent(UUID().uuidString)
            let paths = try StorageLocation.runtime(support: directory, caches: directory)
            let host = RuntimeHost(state: state)
            var changes = 0
            host.onChange = { changes += 1 }
            let startup = Task { try await host.initialize(directories: paths, vault: TestVault(), audio: audio) }
            await Task.yield()
            try await host.update { $0.application = .inactive }
            await host.shutdown()
            let atShutdown = changes
            _ = await startup.result
            await Task.yield()
            precondition(changes == atShutdown)
            do {
                _ = try host.current()
                preconditionFailure("A stopped runtime became available")
            } catch HostFailure.closed {}
        }
    }

    static func run() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        defer { try? FileManager.default.removeItem(at: root) }
        let paths = try StorageLocation.runtime(support: root, caches: root)
        let voice = VoiceCapabilities(microphonePermitted: false, allowBackgroundPlayback: false,
                                      recognition: .unavailable, playback: .unavailable)
        let state = HostState(application: .foreground, network: .online,
                              device: DeviceCapabilities(voice: voice, notificationsPermitted: false))
        let vault = TestVault()
        let audio = SilentAudio()
        let host = RuntimeHost(state: state, location: IdleLocationSensor())
        try await host.initialize(directories: paths, vault: vault, audio: audio)
        try await host.initialize(directories: paths, vault: vault, audio: audio)
        let runtime = try host.current()
        precondition(runtime.currentSession() == nil)
        try await host.update { $0.application = .background }
        try await host.update { $0.application = .foreground }
        let changes = (0..<24).map { index in
            Task { @MainActor in
                try await host.update { $0.application = index.isMultiple(of: 2) ? .inactive : .foreground }
            }
        }
        for change in changes { try await change.value }
        try await host.update { $0.application = .foreground }
        precondition(host.state.application == .foreground)
        try await interruptedStartup(root: root, state: state, audio: audio)
        print("Host initialized, resumed and closed during startup")

        guard CommandLine.arguments.contains("--pairing-stdin") else {
            await host.shutdown()
            return
        }
        guard let full = readLine(), let data = readLine() else { throw HostFailure.invalidPairingTicket }
        try await host.redeem(full)
        let first = try await connectedSession(host)
        let selected = try await first.pairingInstanceId()
        let query = BotQuery(status: nil, owner: nil, inRoster: nil, keyword: nil, labels: [:], cursor: nil, limit: 10)
        if let bot = try await first.queryBots(query: query).items.first {
            let focus = BotFocus()
            var seen = false
            focus.publish = { event in
                if event["generation"] as? String == first.id().generation, event["bot"] as? String == bot.botId,
                   event["opening"] as? String == "second", event["connection"] as? String == "connected",
                   event["name"] as? String == bot.name, event["timeline"] is String {
                    seen = true
                }
            }
            for opening in ["first", "second"] {
                _ = try await focus.command(session: first, id: bot.botId, action: "open", argument: opening)
            }
            _ = try await focus.command(session: first, id: bot.botId, action: "leave", argument: "first")
            _ = try focus.active(generation: first.id().generation, id: bot.botId)
            for action in ["earlier", "latest"] {
                do {
                    _ = try await focus.command(session: first, id: bot.botId, action: action, argument: "first")
                    preconditionFailure("A previous opening moved the live cursor")
                } catch HostFailure.staleOperation {}
            }
            for _ in 0..<120 where !seen { try await Task.sleep(for: .milliseconds(100)) }
            guard seen else { throw HostFailure.staleOperation }
            focus.clear()
            print("A delayed leave did not close the replacement Bot")
        }
        let draft = try await host.current().openComposition(instance: selected, botId: nil)
        _ = try await host.current().saveComposition(instance: selected, botId: nil, revision: draft.revision, text: "Local only", replyTo: nil)
        try await host.redeem(data)
        let second = try await connectedSession(host)
        let secondId = try await second.pairingInstanceId()
        precondition(selected != secondId)
        do {
            _ = try host.session(first.id().generation)
            preconditionFailure("Accepted stale generation")
        } catch HostFailure.staleSession {}
        let privateDraft = try await host.current().openComposition(instance: secondId, botId: nil)
        precondition(privateDraft.content.text.isEmpty)
        for (pairing, bot) in [(selected, nil), (secondId, "bot_private")] {
            do {
                _ = try await host.current().openComposition(instance: pairing, botId: bot)
                preconditionFailure("Draft crossed a pairing or Control boundary")
            } catch {
                let code = HostFailure.code(for: error)
                precondition(code == (pairing == selected ? "stale_session" : "permission_denied"))
            }
        }
        let limited = try await second.snapshot()
        precondition(!limited.environment.planes.control)
        try await host.withPairing(selected) { runtime, pairing in
            _ = try await runtime.activate(pairing: pairing)
        }
        _ = try await connectedSession(host)
        await host.shutdown()
        print("Pairing replacement preserved per-recipient draft isolation")

        let reopened = RuntimeHost(state: state)
        try await reopened.initialize(directories: paths, vault: vault, audio: audio)
        let restored = try await connectedSession(reopened)
        let restoredId = try await restored.pairingInstanceId()
        precondition(restoredId == selected)
        let preserved = try await reopened.current().openComposition(instance: selected, botId: nil)
        precondition(preserved.content.text == "Local only")
        try await reopened.withPairing(secondId) { runtime, pairing in
            _ = try await runtime.removePairing(pairing: pairing)
        }
        try await reopened.withPairing(restoredId) { runtime, pairing in
            _ = try await runtime.removePairing(pairing: pairing)
        }
        let remaining = try await reopened.current().pairings()
        precondition(remaining.isEmpty)
        await reopened.shutdown()
        print("Launch restoration and unpairing passed")
    }
}
