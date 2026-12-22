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
        let old = try consent.request(for: "one", namespace: "daily", chinese: false)
        precondition(old.displayedPhase(now: old.changedAt.addingTimeInterval(20)) == .requesting)
        precondition(old.displayedPhase(now: old.changedAt.addingTimeInterval(31)) == .failed)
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
        precondition(reopened.choice(for: "one")?.phase == .failed)
        precondition(reopened.choice(for: "two")?.phase == .ready)
        precondition(reopened.choice(for: "two")?.chinese == true)
        reopened.forget("two")
        reopened.forget("one")
        precondition(NotificationConsent(preferences).isEmpty)

        let registration = String(repeating: "b", count: 22)
        let body = String(repeating: "A", count: 43)
        let challenge = "c1." + registration + "." + body
        let notification = "n1." + registration + "." + body + body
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
