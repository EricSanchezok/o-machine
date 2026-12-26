// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import RoamieNativeAudio
import UIKit
import o_machine_roamie_ffi

/// One composition root per running application. No React, provider SDK or
/// raw credentials in feature code. The runtime owns the session identity.
@MainActor
final class DeviceHost {
    private let vault = KeychainSecretVault()
    private let directories: StorageDirectories
    private let preferences = UserDefaults.standard
    let runtime: RuntimeHost
    let notifications: NotificationCoordinator
    let voice: VoiceCoordinator
    let lifecycle: DeviceLifecycle
    let progress = ProgressCoordinator()
    let bots = BotFocus()
    let picker = MediaPicker()
    let media: PrivateMedia
    let entries = AppEntries.shared

    init(recordingIntent: RecordingIntent, emit: @escaping (String, [String: Any]) -> Void) throws {
        let manager = FileManager.default
        let support = try manager.url(for: .applicationSupportDirectory, in: .userDomainMask,
                                      appropriateFor: nil, create: true)
        let caches = try manager.url(for: .cachesDirectory, in: .userDomainMask, appropriateFor: nil, create: true)
        directories = try StorageLocation.runtime(support: support, caches: caches)
        media = try PrivateMedia(caches: caches)
        let location = PhoneLocation()
        runtime = RuntimeHost(state: DeviceLifecycle.initial, location: location)
        voice = VoiceCoordinator(host: runtime, device: VoiceDevice(), recordingIntent: recordingIntent)
        notifications = NotificationCoordinator(host: runtime, vault: NativeSecretVault(bridge: vault))
        lifecycle = DeviceLifecycle(host: runtime, voice: voice, notifications: notifications, media: media)
        location.onPromptStateChanged = { [weak lifecycle] open in
            lifecycle?.setLocationPromptOpen(open)
        }
        RoamieSystemEntry.shared.notifications = notifications
        entries.onChange = { emit("entry", [:]) }
        runtime.onChange = { emit("changed", [:]) }
        runtime.onConnected = { [weak notifications] in Task { await notifications?.refresh() } }
        runtime.onStatus = { [weak progress] in progress?.update($0) }
        notifications.changed = { emit("notifications", [:]) }
        voice.publish = { emit("audio", $0) }
        bots.publish = { emit("process", $0) }
        lifecycle.start()
    }

    func initialize() async throws -> [String: String] {
        await lifecycle.updatePermission()
        try await runtime.initialize(directories: directories, vault: vault, audio: voice.inbox)
        let language = preferences.string(forKey: "language") ?? "system"
        RoamieGroup.preferences?.set(language, forKey: "language")
        RoamieGroup.preferences?.set(preferences.string(forKey: "appearance") ?? "system", forKey: "appearance")
        return ["appearance": preferences.string(forKey: "appearance") ?? "system",
                "language": language, "voiceInput": preferences.string(forKey: "voiceInput") ?? "dictation"]
    }

    func setPreference(_ key: String, value: String) async throws {
        switch (key, value) {
        case ("voiceInput", "audio_message"), ("voiceInput", "dictation"):
            preferences.set(value, forKey: key)
        case ("appearance", "light"), ("appearance", "dark"), ("appearance", "system"),
             ("language", "zh-Hans"), ("language", "en"), ("language", "system"):
            preferences.set(value, forKey: key)
            RoamieGroup.preferences?.set(value, forKey: key)
            progress.reloadWidgets()
            if key == "language" { await notifications.refresh() }
        default: throw HostFailure.unavailable
        }
    }

    func resolvePairing(id: String, accept: Bool) async throws {
        let uri = try entries.takeInvitation(id)
        guard accept else { return }
        voice.suspendAudio()
        bots.clear()
        try await runtime.redeem(uri)
    }

    func submit(generation: String, bot: String?, revision: String, files: [String], references: String) async throws {
        try await runtime.withSession(generation) { session in
            try await media.submit(files, revision: revision, session: session, bot: bot, references: references)
        }
    }

    func resolveShare(id: String, generation: String?, bot: String?, original: Bool) async throws {
        let share = try entries.takeShare(id)
        // The media owner releases every file even after cancellation or a stale selection.
        let session = generation.flatMap { try? runtime.session($0) }
        try await media.resolve(share, session: session, bot: bot, original: original)
        if let generation { _ = try runtime.session(generation) }
    }

    func shareDiagnostics(_ generation: String, from presenter: UIViewController) async throws {
        let (view, instance) = try await runtime.withSession(generation) { session in
            try await (session.snapshot(), session.pairingInstanceId())
        }
        let text = """
        Roamie
        iOS \(UIDevice.current.systemVersion)
        Data \(view.environment.data)
        Signal \(view.environment.signal)
        Outbox \(view.chat.outbox.count)
        """
        try presentShare(text + (voice.diagnostics?.summary(for: instance) ?? ""), from: presenter)
    }

    func presentShare(_ item: Any, from presenter: UIViewController, retaining original: OriginalFile? = nil) throws {
        guard presenter.viewIfLoaded?.window != nil, presenter.presentedViewController == nil else {
            throw HostFailure.unavailable
        }
        let sheet = UIActivityViewController(activityItems: [item], applicationActivities: nil)
        if let original {
            sheet.completionWithItemsHandler = { _, _, _, _ in withExtendedLifetime(original) {} }
        }
        if let popover = sheet.popoverPresentationController {
            let bounds = presenter.view.bounds
            popover.sourceView = presenter.view
            popover.sourceRect = CGRect(x: bounds.midX, y: bounds.midY, width: 1, height: 1)
            popover.permittedArrowDirections = []
        }
        presenter.present(sheet, animated: true)
    }

    func shutdown() async {
        if RoamieSystemEntry.shared.notifications === notifications {
            RoamieSystemEntry.shared.notifications = nil
            entries.onChange = nil
        }
        runtime.onChange = nil
        runtime.onConnected = nil
        lifecycle.stop()
        notifications.shutdown()
        picker.stop()
        bots.clear()
        voice.publish = nil
        await voice.shutdown()
        await runtime.shutdown()
    }
}
