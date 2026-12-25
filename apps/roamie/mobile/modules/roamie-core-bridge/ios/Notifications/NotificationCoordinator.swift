// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import UIKit
import UserNotifications
import o_machine_roamie_ffi

@MainActor
final class NotificationCoordinator {
    private let host: RuntimeHost
    private let vault: NativeSecretVault
    private let consent: NotificationConsent
    private let origins: [String]
    private let application: String
    private let supported: Bool
    private let center = UNUserNotificationCenter.current()
    private var refreshed = Set<String>()
    private var submitting = Set<String>()
    private var timeout: Task<Void, Never>?
    private var request: (instance: String, choice: NotificationChoice)?
    var changed: (() -> Void)?

    init(host: RuntimeHost, vault: NativeSecretVault, preferences: UserDefaults = .standard) {
        self.host = host
        self.vault = vault
        self.consent = NotificationConsent(preferences)
        let bundle = Bundle.main
        self.application = bundle.bundleIdentifier ?? ""
        self.origins = bundle.object(forInfoDictionaryKey: "RoamieRelayOrigins") as? [String] ?? []
        self.supported = bundle.object(forInfoDictionaryKey: "RoamieRemoteNotifications") as? Bool == true
            && !application.isEmpty && !origins.isEmpty
    }

    private func permission() async -> NotificationPermission {
        switch await center.notificationSettings().authorizationStatus {
        case .authorized, .provisional, .ephemeral: return .granted
        case .notDetermined: return .undetermined
        default: return .blocked
        }
    }

    func permitted() async -> Bool {
        await permission() == .granted
    }

    func requestInitialPermission() async throws {
        guard supported else { return }
        guard host.state.application == .foreground else { throw HostFailure.staleOperation }
        guard await permission() == .undetermined else { return }
        let granted = try await center.requestAuthorization(options: [.alert, .sound])
        consent.recordSystemGrant(granted)
        try await host.update { $0.device.notificationsPermitted = granted }
        changed?()
    }

    func deferReminder(generation: String) async throws {
        let instance = try await host.session(generation).pairingInstanceId()
        consent.deferReminder(instance)
        changed?()
    }

    func settings(generation: String) async throws -> String {
        try await host.withSession(generation) { session in
            let directory = try await NotificationDirectory.load(session: session, origins: origins)
            let instance = try await session.pairingInstanceId()
            let permission = await permission()
            return try directory.display(choice: consent.choice(for: instance), permission: permission,
                                         supported: supported, initialGrant: consent.hasInitialGrant(instance),
                                         reminderAt: consent.reminderAt(instance, permitted: permission == .granted))
        }
    }

    func enable(generation: String, namespace: String, distributor: String?) async throws {
        guard distributor == nil, supported else { throw HostFailure.notificationUnsupported }
        let session = try host.session(generation)
        let directory = try await NotificationDirectory.loadLive(session: session, origins: origins)
        try directory.validateEnrollmentTarget(namespace)
        let permission = try await center.requestAuthorization(options: [.alert, .sound])
        try await host.update { $0.device.notificationsPermitted = permission }
        guard permission else {
            consent.recordSystemGrant(false)
            changed?()
            throw HostFailure.permissionRequired
        }
        let instance = try await session.pairingInstanceId()
        _ = try host.session(generation)
        try requestAddress(instance: instance, namespace: namespace)
    }

    private func requestAddress(instance: String, namespace: String) throws {
        guard !submitting.contains(instance) else { throw HostFailure.staleOperation }
        if let old = request, old.instance != instance {
            consent.finish(for: old.instance, request: old.choice.id, phase: .refresh)
        }
        let choice = try consent.request(for: instance, namespace: namespace, chinese: RoamieGroup.simplifiedChinese)
        request = (instance, choice)
        timeout?.cancel()
        timeout = Task { [weak self] in
            do { try await Task.sleep(for: .seconds(NotificationChoice.addressTimeout)) }
            catch { return }
            if self?.request?.choice.id == choice.id { self?.registrationFailed() }
        }
        UIApplication.shared.registerForRemoteNotifications()
        changed?()
    }

    func registrationFailed() {
        guard let pending = request else { return }
        request = nil
        timeout?.cancel()
        let failurePhase: NotificationChoice.Phase = pending.choice.previouslyReady ? .refresh : .failed
        consent.finish(for: pending.instance, request: pending.choice.id, phase: failurePhase)
        changed?()
    }

    func registered(deviceToken: Data) async {
        guard supported, !deviceToken.isEmpty, deviceToken.count <= 2048 else {
            registrationFailed()
            return
        }
        guard let pending = request else {
            // A token rotation can be delivered independently of a request.
            // A fresh registration also updates any other opted-in pairings on activation.
            refreshed.removeAll()
            await refresh()
            return
        }
        request = nil
        timeout?.cancel()
        let instance = pending.instance
        let choice = pending.choice
        guard consent.choice(for: instance) == choice, submitting.insert(instance).inserted else { return }
        let failurePhase: NotificationChoice.Phase = choice.previouslyReady ? .refresh : .failed
        var phase: NotificationChoice.Phase = .refresh
        defer {
            submitting.remove(instance)
            consent.finish(for: instance, request: choice.id, phase: phase)
            if phase == .ready { refreshed.insert(instance) }
            changed?()
        }
        do {
            guard await permitted(), host.state.application == .foreground,
                  let active = try host.current().currentSession(),
                  try await active.pairingInstanceId() == instance, consent.choice(for: instance) == choice else {
                return
            }
            let address = try Self.address(deviceToken, application: application)
            try await active.enrollNotifications(namespace: choice.namespace, trustedOrigins: origins,
                                                 address: address, chinese: choice.chinese)
            phase = .ready
        } catch { phase = failurePhase }
    }

    static func address(_ token: Data, application: String) throws -> String {
        let value = ["provider": "apns", "application": application,
                     "token": token.map { String(format: "%02x", $0) }.joined()]
        return String(decoding: try JSONSerialization.data(withJSONObject: value), as: UTF8.self)
    }

    func refresh() async {
        guard supported, host.state.application == .foreground, !consent.isEmpty else { return }
        do {
            guard await permitted(), let active = try host.current().currentSession() else { return }
            let instance = try await active.pairingInstanceId()
            guard let choice = consent.choice(for: instance), request?.instance != instance,
                  !submitting.contains(instance) else { return }
            if choice.shouldRefresh(now: Date(), chinese: RoamieGroup.simplifiedChinese,
                                    alreadyRefreshed: refreshed.contains(instance)) {
                try requestAddress(instance: instance, namespace: choice.namespace)
            }
        } catch { changed?() }
    }

    /// Only route challenges can be handled automatically. A user gesture is
    /// required to activate a pairing or open a conversation.
    func confirmIfVisible(_ hint: String) async -> Bool {
        guard NotificationHint.isVerification(hint), host.state.application == .foreground, !consent.isEmpty else { return false }
        do {
            _ = try await resolve(hint)
            return true
        } catch { return false }
    }

    func resolve(_ hint: String) async throws -> String {
        guard supported, host.state.application == .foreground, UIApplication.shared.isProtectedDataAvailable else {
            throw HostFailure.unavailable
        }
        let result = try await host.current().acceptNotification(hint: hint, trustedOrigins: origins)
        changed?()
        return result
    }

    func disable(generation: String) async throws -> Bool {
        let session = try host.session(generation)
        let instance = try await session.pairingInstanceId()
        guard submitting.insert(instance).inserted else { throw HostFailure.staleOperation }
        defer { submitting.remove(instance) }
        let pending = await delivered(for: instance)
        let revoked = try await session.disableNotifications()
        forget(instance, notices: pending)
        consent.disableReminder(instance)
        return revoked
    }

    func delivered(for instance: String) async -> [String] {
        guard supported else { return [] }
        let notices = await center.deliveredNotifications()
        return notices.compactMap { item in
            guard let hint = NotificationHint.read(item.request.content.userInfo),
                  recognizesNotification(vault: vault, instanceId: instance, hint: hint, trustedOrigins: origins) else {
                return nil
            }
            return item.request.identifier
        }
    }

    func forget(_ instance: String, notices: [String] = []) {
        if request?.instance == instance {
            timeout?.cancel()
            request = nil
        }
        consent.forget(instance)
        refreshed.remove(instance)
        if !notices.isEmpty { center.removeDeliveredNotifications(withIdentifiers: notices) }
        if supported && consent.isEmpty { UIApplication.shared.unregisterForRemoteNotifications() }
        changed?()
    }

    func shutdown() {
        timeout?.cancel()
        request = nil
        changed = nil
    }
}
