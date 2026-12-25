// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation

struct NotificationChoice: Codable, Equatable, Sendable {
    enum Phase: String, Codable, Sendable {
        case requesting, ready, refresh, failed
    }
    let id: UUID
    let namespace: String
    let phase: Phase
    let changedAt: Date
    let chinese: Bool
    let previouslyReady: Bool

    static let addressTimeout: TimeInterval = 30
    var addressDeadline: Date { changedAt.addingTimeInterval(Self.addressTimeout) }

    init(id: UUID, namespace: String, phase: Phase, changedAt: Date, chinese: Bool, previouslyReady: Bool = false) {
        self.id = id
        self.namespace = namespace
        self.phase = phase
        self.changedAt = changedAt
        self.chinese = chinese
        self.previouslyReady = previouslyReady
    }

    init(from decoder: Decoder) throws {
        let container = try decoder.container(keyedBy: CodingKeys.self)
        id = try container.decode(UUID.self, forKey: .id)
        namespace = try container.decode(String.self, forKey: .namespace)
        phase = try container.decode(Phase.self, forKey: .phase)
        changedAt = try container.decode(Date.self, forKey: .changedAt)
        chinese = try container.decode(Bool.self, forKey: .chinese)
        previouslyReady = try container.decodeIfPresent(Bool.self, forKey: .previouslyReady)
            ?? (phase == .ready || phase == .refresh)
    }

    func displayedPhase(now: Date) -> Phase {
        if phase == .requesting && !(changedAt..<addressDeadline).contains(now) {
            return previouslyReady ? .refresh : .failed
        }
        return phase
    }

    func shouldRefresh(now: Date, chinese: Bool, alreadyRefreshed: Bool) -> Bool {
        switch phase {
        case .refresh:
            return true
        case .requesting:
            return previouslyReady && displayedPhase(now: now) == .refresh
        case .ready:
            let elapsed = now.timeIntervalSince(changedAt)
            return !alreadyRefreshed || self.chinese != chinese || !(0...86_400).contains(elapsed)
        case .failed:
            return false
        }
    }
}

/// No address, device token or OMS credential is persisted in preferences.
/// A registration callback may complete after an explicit disable or replacement.
@MainActor
final class NotificationConsent {
    private static let key = "roamie.push.consent"
    private let preferences: UserDefaults
    private var choices: [String: NotificationChoice]

    init(_ preferences: UserDefaults) {
        self.preferences = preferences
        choices = preferences.data(forKey: Self.key).flatMap {
            try? JSONDecoder().decode([String: NotificationChoice].self, from: $0)
        } ?? [:]
    }

    private static let reminderInterval = 3.0 * 24 * 60 * 60 * 1000

    // Never reuse a grant on another pairing or after this onboarding flow ends.
    private var grantedAt: TimeInterval?
    private var firstPairing: String?

    func hasInitialGrant(_ instance: String, now: TimeInterval = ProcessInfo.processInfo.systemUptime) -> Bool {
        guard let grantedAt, (0...1800).contains(now - grantedAt) else { return false }
        if firstPairing == nil { firstPairing = instance }
        return firstPairing == instance
    }

    func recordSystemGrant(_ granted: Bool, now: TimeInterval = ProcessInfo.processInfo.systemUptime) {
        grantedAt = granted ? now : nil
        firstPairing = nil
        preferences.set(Date().timeIntervalSince1970 * 1000, forKey: "notifications.requested")
    }

    func reminderAt(_ instance: String, permitted: Bool) -> Double {
        let reminder = preferences.double(forKey: "notifications." + instance)
        if reminder != 0 || permitted { return reminder }
        let requested = preferences.double(forKey: "notifications.requested")
        return requested > 0 ? requested + Self.reminderInterval : 0
    }

    func deferReminder(_ instance: String) {
        grantedAt = nil
        preferences.set(Date().timeIntervalSince1970 * 1000 + Self.reminderInterval,
                        forKey: "notifications." + instance)
    }

    func disableReminder(_ instance: String) {
        grantedAt = nil
        preferences.set(-1, forKey: "notifications." + instance)
    }

    var isEmpty: Bool { choices.isEmpty }

    func choice(for instance: String) -> NotificationChoice? { choices[instance] }

    func request(for instance: String, namespace: String, chinese: Bool) throws -> NotificationChoice {
        if let existing = choices[instance], existing.namespace != namespace {
            throw HostFailure.notificationDisableFirst
        }
        grantedAt = nil
        preferences.removeObject(forKey: "notifications." + instance)
        let hadReady = choices[instance].map { $0.previouslyReady || $0.phase == .ready } ?? false
        let choice = NotificationChoice(id: UUID(), namespace: namespace, phase: .requesting,
                                        changedAt: Date(), chinese: chinese, previouslyReady: hadReady)
        choices[instance] = choice
        persist()
        return choice
    }

    func finish(for instance: String, request: UUID, phase: NotificationChoice.Phase) {
        guard let choice = choices[instance], choice.id == request, choice.phase == .requesting else { return }
        choices[instance] = NotificationChoice(id: request, namespace: choice.namespace, phase: phase,
                                               changedAt: Date(), chinese: choice.chinese,
                                               previouslyReady: choice.previouslyReady || phase == .ready)
        persist()
    }

    func forget(_ instance: String) {
        preferences.removeObject(forKey: "notifications." + instance)
        choices.removeValue(forKey: instance)
        persist()
    }

    private func persist() {
        preferences.set(try? JSONEncoder().encode(choices), forKey: Self.key)
    }
}
