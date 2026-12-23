// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation

@main
enum NotificationProbe {
    @MainActor static func main() throws {
        let suite = "dev.omachine.roamie.notification-test." + UUID().uuidString
        let preferences = UserDefaults(suiteName: suite)!
        defer { preferences.removePersistentDomain(forName: suite) }

        let consent = NotificationConsent(preferences)
        consent.recordSystemGrant(true, now: 10)
        precondition(consent.hasInitialGrant("one", now: 10))
        precondition(!consent.hasInitialGrant("two", now: 11))
        precondition(!consent.hasInitialGrant("one", now: 1811))
        precondition(!NotificationConsent(preferences).hasInitialGrant("one", now: 12))
        consent.deferReminder("one")
        precondition(consent.reminderAt("one", permitted: true) > Date().timeIntervalSince1970 * 1000)
        precondition(consent.reminderAt("two", permitted: true) == 0)
        consent.disableReminder("one")
        precondition(NotificationConsent(preferences).reminderAt("one", permitted: true) == -1)
        let old = try consent.request(for: "one", namespace: "daily", chinese: false)
        precondition(!consent.hasInitialGrant("one", now: 13) && consent.reminderAt("one", permitted: true) == 0)
        precondition(old.displayedPhase(now: old.changedAt.addingTimeInterval(20)) == .requesting)
        precondition(!old.shouldRefresh(now: old.changedAt.addingTimeInterval(20), chinese: false, alreadyRefreshed: false))
        let restarted = NotificationConsent(preferences).choice(for: "one")
        precondition(restarted?.addressDeadline == old.changedAt.addingTimeInterval(30))
        precondition(restarted?.previouslyReady == false)
        precondition(old.displayedPhase(now: old.addressDeadline) == .failed)
        precondition(old.displayedPhase(now: old.changedAt.addingTimeInterval(-1)) == .failed)
        precondition(!old.shouldRefresh(now: old.addressDeadline, chinese: false, alreadyRefreshed: false))
        do {
            _ = try consent.request(for: "one", namespace: "untrusted", chinese: false)
            preconditionFailure("Switching the relay requires an explicit disable")
        } catch HostFailure.notificationDisableFirst {}

        let second = try consent.request(for: "two", namespace: "daily", chinese: true)
        consent.forget("one")
        consent.finish(for: "one", request: old.id, phase: .ready)
        precondition(consent.choice(for: "one") == nil)
        let current = try consent.request(for: "one", namespace: "daily", chinese: true)
        consent.finish(for: "one", request: old.id, phase: .ready)
        consent.finish(for: "two", request: second.id, phase: .ready)
        precondition(consent.choice(for: "one") == current)
        consent.finish(for: "one", request: current.id, phase: .failed)
        consent.finish(for: "one", request: current.id, phase: .ready)
        let reopened = NotificationConsent(preferences)
        let failedInitial = reopened.choice(for: "one")!
        precondition(failedInitial.phase == .failed && !failedInitial.previouslyReady)
        precondition(!failedInitial.shouldRefresh(now: Date(), chinese: true, alreadyRefreshed: false))
        let readyTwo = reopened.choice(for: "two")!
        precondition(readyTwo.phase == .ready && readyTwo.chinese == true && readyTwo.previouslyReady)
        precondition(readyTwo.shouldRefresh(now: readyTwo.changedAt, chinese: true, alreadyRefreshed: false))
        precondition(!readyTwo.shouldRefresh(now: readyTwo.changedAt.addingTimeInterval(10), chinese: true, alreadyRefreshed: true))
        precondition(readyTwo.shouldRefresh(now: readyTwo.changedAt.addingTimeInterval(10), chinese: false, alreadyRefreshed: true))
        let refreshingTwo = try reopened.request(for: "two", namespace: "daily", chinese: false)
        precondition(refreshingTwo.previouslyReady)
        precondition(refreshingTwo.displayedPhase(now: refreshingTwo.addressDeadline) == .refresh)
        precondition(!refreshingTwo.shouldRefresh(now: refreshingTwo.changedAt.addingTimeInterval(10), chinese: false, alreadyRefreshed: false))
        precondition(refreshingTwo.shouldRefresh(now: refreshingTwo.addressDeadline, chinese: false, alreadyRefreshed: false))
        // Legacy stored JSON without previouslyReady still decodes cleanly.
        let legacyJSON = """
        {"legacy":{"id":"\(UUID().uuidString)","namespace":"daily","phase":"ready","changedAt":0,"chinese":false}}
        """
        preferences.set(Data(legacyJSON.utf8), forKey: "roamie.push.consent")
        let legacy = NotificationConsent(preferences).choice(for: "legacy")
        precondition(legacy?.phase == .ready && legacy?.previouslyReady == true)
        reopened.forget("two")
        reopened.forget("one")
        precondition(NotificationConsent(preferences).isEmpty)

        let registration = String(repeating: "b", count: 22)
        let body = String(repeating: "A", count: 43)
        let challenge = "c1." + registration + "." + body
        let notification = "n1." + registration + "." + body + body
        precondition(NotificationHint.isVerification(challenge))
        precondition(!NotificationHint.isVerification(notification))
        for value in [challenge, notification] {
            let result = NotificationHint.read(["roamie_hint": value, "url": "om://p/ignored"])
            precondition(result == value)
        }
        for invalid in [notification + ".", challenge + " ", "c1..", "om://p/invalid",
                        "n1." + registration + "." + body, String(notification.dropLast()) + "/",
                        String(notification.dropLast()) + "中", "c1." + registration + "." + body + "."] {
            precondition(NotificationHint.read(["roamie_hint": invalid]) == nil)
        }
        precondition(NotificationHint.read(["roamie_hint": 0]) == nil)
        print("Push consent, rotation, timeout, per-pairing disable and hint shape passed")
    }
}
