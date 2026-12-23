// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ExpoModulesCore
import UIKit

/// Expo may call synchronous gesture functions on its JS thread. RecordingIntent
/// is lock-protected. All other mutable state is confined to MainActor.
public final class RoamieCoreBridgeModule: Module, @unchecked Sendable {
    private let recordingIntent = RecordingIntent()
    @MainActor private var device: DeviceHost?
    @MainActor private var closed = false

    public func definition() -> ModuleDefinition {
        Name("RoamieCoreBridge")
        Events("changed", "entry", "process", "audio", "notifications")
        View(NativePhotoView.self) { [weak self] in
            Events("onPhotoLoad")
            Prop("source") { (view: NativePhotoView, source: [String: String]?) in
                guard let generation = source?["generation"], let kind = source?["kind"],
                      let id = source?["id"] else {
                    view.bind(nil)
                    return
                }
                let purpose = source?["purpose"]
                let mime = source?["mime"]
                let name = source?["name"]
                view.bind(source) { [weak self] in
                    guard let device = self?.device else { return nil }
                    return try await device.runtime.withSession(generation) { session in
                        if purpose == "viewer" || purpose == "original", let mime, name != nil {
                            if kind == "blob", purpose == "viewer" {
                                let token = MediaCancellation()
                                let bytes = try await withTaskCancellationHandler {
                                    try await session.viewerPhotoPreview(blobId: id, cancellation: token)
                                } onCancel: { token.cancel() }
                                if let bytes { return UIImage(data: bytes) }
                            }
                            let photo = try await device.media.photo(session: session, kind: kind, id: id, mime: mime)
                            defer { try? FileManager.default.removeItem(at: photo.file) }
                            let image = try await photo.decode()
                            return UIImage(cgImage: image)
                        }
                        let data = try await device.media.thumbnail(
                            session: session, kind: kind, id: id, purpose: purpose
                        )
                        return data.flatMap { UIImage(data: $0) }
                    }
                }
            }
        }
        OnDestroy { [self] in
            Task { @MainActor in
                closed = true
                let previous = device
                device = nil
                await previous?.shutdown()
            }
        }

        AsyncFunction("initialize") { (promise: Promise) in
            self.perform(promise) { try await $0.initialize() }
        }
        AsyncFunction("readHome") { (promise: Promise) in
            self.perform(promise) { try await $0.runtime.current().homeView() }
        }
        AsyncFunction("nextEntry") { (promise: Promise) in
            self.perform(promise) { device in
                // A tap can arrive before didBecomeActive. DeviceLifecycle signals
                // entries again after submitting foreground state to the runtime.
                guard device.runtime.state.application == .foreground,
                      UIApplication.shared.isProtectedDataAvailable else { return nil }
                return try await device.entries.next(media: device.media)
            }
        }
        AsyncFunction("preference") { (key: String, value: String, promise: Promise) in
            self.perform(promise) {
                try await $0.setPreference(key, value: value)
                return nil
            }
        }
        AsyncFunction("previewPairing") { (source: String, entry: String?, promise: Promise) in
            self.perform(promise) { device in
                try await device.entries.preview(source: source, entry: entry, presenter: self.presenter())
            }
        }
        AsyncFunction("resolvePairing") { (id: String, accept: Bool, promise: Promise) in
            self.perform(promise) {
                try await $0.resolvePairing(id: id, accept: accept)
                return nil
            }
        }
        AsyncFunction("activate") { (instance: String, promise: Promise) in
            self.perform(promise) { device in
                device.voice.suspendAudio()
                device.bots.clear()
                try await device.runtime.withPairing(instance) { runtime, pairing in
                    _ = try await runtime.activate(pairing: pairing)
                }
                return nil
            }
        }
        AsyncFunction("removePairing") { (instance: String, promise: Promise) in
            self.perform(promise) { device in
                let notices = await device.notifications.delivered(for: instance)
                device.voice.suspendAudio()
                device.bots.clear()
                try await device.runtime.withPairing(instance) { runtime, pairing in
                    _ = try await runtime.removePairing(pairing: pairing)
                }
                device.notifications.forget(instance, notices: notices)
                return nil
            }
        }
        AsyncFunction("abandonBlockedOutbox") { (instance: String, expectedCount: Int, promise: Promise) in
            self.perform(promise) { device in
                guard expectedCount > 0 else { throw HostFailure.staleOperation }
                try await device.runtime.withPairing(instance) { runtime, pairing in
                    try await runtime.abandonBlockedOutbox(pairing: pairing, expectedCount: UInt64(expectedCount))
                }
                return nil
            }
        }

        AsyncFunction("mediaCacheBytes") { (instance: String, promise: Promise) in
            self.perform(promise) { device in
                Double(try await device.runtime.current().mediaCacheBytes(instance: instance))
            }
        }
        AsyncFunction("clearMediaCache") { (instance: String, promise: Promise) in
            self.perform(promise) { device in
                try await device.runtime.current().clearMediaCache(instance: instance)
                return nil
            }
        }
        AsyncFunction("openDraft") { (instance: String, bot: String?, promise: Promise) in
            self.perform(promise) { device in
                let draft = try await device.runtime.current().openComposition(instance: instance, botId: bot)
                return [
                    "revision": draft.revision,
                    "text": draft.content.text,
                    "replyTo": draft.replyTo as Any? ?? NSNull(),
                    "awaitingReceipt": draft.awaitingReceipt
                ] as [String: Any]
            }
        }
        AsyncFunction("saveDraft") { (instance: String, bot: String?, revision: String, text: String,
                                      replyTo: String?, promise: Promise) in
            self.perform(promise) { device in
                try await device.runtime.current().saveComposition(
                    instance: instance, botId: bot, revision: revision, text: text, replyTo: replyTo
                )
            }
        }
        AsyncFunction("screenAction") { (generation: String, request: String, promise: Promise) in
            self.perform(promise) { device in
                try await device.runtime.withSession(generation) { try await $0.screenAction(request: request) }
            }
        }
        AsyncFunction("bot") { (generation: String, bot: String, command: String, argument: String, promise: Promise) in
            self.perform(promise) { device in
                try await device.runtime.withSession(generation) {
                    try await device.bots.command(session: $0, id: bot, action: command, argument: argument)
                }
            }
        }
        AsyncFunction("submit") { (generation: String, bot: String?, revision: String, files: [String], references: String,
                                   promise: Promise) in
            self.perform(promise) { device in
                try await device.submit(generation: generation, bot: bot, revision: revision,
                                        files: files, references: references)
                return nil
            }
        }
        AsyncFunction("pick") { (source: String, promise: Promise) in
            self.perform(promise) { device in
                guard let batch = try await device.picker.pick(source: source, from: self.presenter()) else { return [] }
                return try await device.media.accept(batch).map(\.display)
            }
        }
        Function("releaseFile") { (id: String) in
            _ = Task { @MainActor [self] in await device?.media.release(id) }
        }
        AsyncFunction("openFile") { (generation: String, kind: String, id: String, mime: String,
                                     name: String, promise: Promise) in
            self.perform(promise) { device in
                let presenter = try self.presenter()
                try await device.runtime.withSession(generation) { session in
                    let file = try await device.media.preview(
                        session: session, kind: kind, id: id, mime: mime, name: name
                    )
                    guard (try? device.runtime.session(generation)) != nil else {
                        try? FileManager.default.removeItem(at: file)
                        throw HostFailure.staleSession
                    }
                    try DocumentPreview.show(file, name: name, from: presenter)
                }
                return nil
            }
        }
        AsyncFunction("exportFile") { (generation: String, kind: String, id: String, mime: String,
                                       name: String, action: String, promise: Promise) in
            self.perform(promise) { device in
                // Recheck before handing off the file. Returning from a system
                // picker can change generations after a successful export.
                let session = try device.runtime.session(generation)
                if action == "copy" {
                    let photo = try await device.media.photo(session: session, kind: kind, id: id, mime: mime)
                    defer { try? FileManager.default.removeItem(at: photo.file) }
                    let data = try await photo.copyData()
                    _ = try device.runtime.session(generation)
                    UIPasteboard.general.setData(data, forPasteboardType: photo.type.identifier)
                    return nil
                }
                let original: URL
                if mime.lowercased().hasPrefix("image/") {
                    original = try await device.media.photo(session: session, kind: kind, id: id, mime: mime).file
                } else {
                    original = try await device.media.preview(session: session, kind: kind, id: id, mime: mime, name: name)
                }
                let file = try await device.media.prepareExport(original, name: name)
                let directory = file.deletingLastPathComponent()
                var shared = false
                defer { if !shared { try? FileManager.default.removeItem(at: directory) } }
                _ = try device.runtime.session(generation)
                switch action {
                case "save":
                    try await device.picker.save(file, from: self.presenter())
                case "share":
                    try device.presentShare(file, from: self.presenter(), removeAfter: directory)
                    shared = true
                default: throw HostFailure.invalidAttachment
                }
                return nil
            }
        }
        AsyncFunction("resolveShare") { (id: String, generation: String?, bot: String?,
                                         original: Bool, promise: Promise) in
            self.perform(promise) {
                try await $0.resolveShare(id: id, generation: generation, bot: bot, original: original)
                return nil
            }
        }

        AsyncFunction("requestMicrophonePermission") { (promise: Promise) in
            self.perform(promise) { device in
                try await device.lifecycle.requireMicrophone()
                return nil
            }
        }
        Function("touchFeedback") { (kind: String) in
            Task { @MainActor in
                guard UIApplication.shared.applicationState == .active else { return }
                switch kind {
                case "hold": UIImpactFeedbackGenerator(style: .medium).impactOccurred()
                case "threshold": UISelectionFeedbackGenerator().selectionChanged()
                default: break
                }
            }
        }
        Function("updateRecordingIntent") { (id: String, active: Bool) in self.recordingIntent.update(id, active: active) }
        AsyncFunction("voice") { (generation: String, command: String, argument: String, promise: Promise) in
            self.perform(promise) { device in
                try await device.voice.command(generation: generation, action: command, argument: argument) {
                    try await device.lifecycle.requireMicrophone()
                }
                return nil
            }
        }
        AsyncFunction("speechTarget") { (generation: String, promise: Promise) in
            self.perform(promise) { device in
                try device.voice.preferredSpeech(device.runtime.session(generation))
            }
        }
        AsyncFunction("selectSpeech") { (generation: String, namespace: String?, promise: Promise) in
            self.perform(promise) { device in
                try device.voice.selectSpeech(device.runtime.session(generation), namespace: namespace)
                return nil
            }
        }
        AsyncFunction("previewVoice") { (generation: String, owner: String, namespace: String, voice: String,
                                         chinese: Bool, revision: String, synthesisSpeed: Double?, promise: Promise) in
            self.perform(promise) { device in
                try await device.runtime.withSession(generation) {
                    try await device.voice.preview($0, owner: owner, namespace: namespace, voice: voice,
                                                   chinese: chinese, revision: revision, synthesisSpeed: synthesisSpeed)
                }
                return nil
            }
        }

        AsyncFunction("requestInitialNotifications") { (promise: Promise) in
            self.perform(promise) { device in
                try await device.notifications.requestInitialPermission()
                return nil
            }
        }
        AsyncFunction("deferNotifications") { (generation: String, promise: Promise) in
            self.perform(promise) { device in
                try await device.notifications.deferReminder(generation: generation)
                return nil
            }
        }
        AsyncFunction("notificationSettings") { (generation: String, promise: Promise) in
            self.perform(promise) { try await $0.notifications.settings(generation: generation) }
        }
        AsyncFunction("enableNotifications") { (generation: String, namespace: String, distributor: String?,
                                                promise: Promise) in
            self.perform(promise) {
                try await $0.notifications.enable(generation: generation, namespace: namespace, distributor: distributor)
                return nil
            }
        }
        AsyncFunction("disableNotifications") { (generation: String, promise: Promise) in
            self.perform(promise) { try await $0.notifications.disable(generation: generation) }
        }
        AsyncFunction("updateNotificationPreferences") { (generation: String, preferences: String, promise: Promise) in
            self.perform(promise) { device in
                try await device.runtime.withSession(generation) {
                    try await $0.updateNotificationPreferences(preferences: preferences)
                }
                return nil
            }
        }
        AsyncFunction("pinProgress") { (generation: String, bot: String?, expected: String?, promise: Promise) in
            self.perform(promise) { device in
                try await device.runtime.withSession(generation) {
                    try await $0.pinProgress(botId: bot, expected: expected)
                }
                return device.progress.activitiesEnabled
            }
        }
        AsyncFunction("unpinProgress") { (reference: String, promise: Promise) in
            self.perform(promise) { device in
                try await device.runtime.current().unpinProgress(reference: reference)
                return nil
            }
        }
        AsyncFunction("resolveDestination") { (id: String, open: Bool, promise: Promise) in
            self.perform(promise) { device in
                let entry = try device.entries.takeConversation(id)
                guard open else { return nil }
                guard device.runtime.state.application == .foreground,
                      UIApplication.shared.isProtectedDataAvailable else { throw HostFailure.unavailable }
                switch entry {
                case .notification(let hint): return try await device.notifications.resolve(hint)
                case .progress(let reference): return try await device.runtime.current().openProgress(reference: reference)
                }
            }
        }

        AsyncFunction("copyText") { (text: String, promise: Promise) in
            self.perform(promise) { _ in
                UIPasteboard.general.string = text
                return nil
            }
        }
        AsyncFunction("shareDiagnostics") { (generation: String, promise: Promise) in
            self.perform(promise) {
                try await $0.shareDiagnostics(generation, from: self.presenter())
                return nil
            }
        }
        Function("openSettings") {
            _ = Task { @MainActor in
                if let url = URL(string: UIApplication.openSettingsURLString) {
                    await UIApplication.shared.open(url)
                }
            }
        }
        Function("openNotificationSettings") {
            _ = Task { @MainActor in
                if let url = URL(string: UIApplication.openNotificationSettingsURLString),
                   await UIApplication.shared.open(url) { return }
                if let url = URL(string: UIApplication.openSettingsURLString) {
                    await UIApplication.shared.open(url)
                }
            }
        }
    }

    @MainActor private func presenter() throws -> UIViewController {
        guard let presenter = appContext?.utilities?.currentViewController() else { throw HostFailure.unavailable }
        return presenter
    }

    /// Keep platform errors, secrets and paths out of the JavaScript rejection.
    private func perform(_ promise: Promise, _ action: @escaping @MainActor (DeviceHost) async throws -> Any?) {
        Task { @MainActor [self] in
            do {
                guard !closed else { throw HostFailure.closed }
                if device == nil {
                    device = try DeviceHost(recordingIntent: recordingIntent) { [weak self] event, fields in
                        guard let self, !self.closed else { return }
                        self.sendEvent(event, fields)
                    }
                }
                guard let device else { throw HostFailure.closed }
                let result = try await action(device)
                promise.resolve(result)
            } catch {
                let code: String
                switch error {
                case ImportFailure.tooLarge: code = "media_too_large"
                case is ImportFailure: code = "invalid_attachment"
                default: code = HostFailure.code(for: error)
                }
                promise.reject(code, "Roamie could not complete the request.")
            }
        }
    }
}
