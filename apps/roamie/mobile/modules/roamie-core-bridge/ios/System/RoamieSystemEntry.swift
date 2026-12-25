// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import UIKit
import UserNotifications

/// Entry point used by the generated application delegate, before React starts.
/// UIKit delivers the actual URL via open(_:); a tap via the notification delegate.
/// Never duplicate those entries by forwarding launch options to JavaScript.
@MainActor
public final class RoamieSystemEntry: NSObject, UNUserNotificationCenterDelegate {
    public static let shared = RoamieSystemEntry()
    weak var notifications: NotificationCoordinator?
    private override init() { super.init() }

    public func prepare(
        _ options: [UIApplication.LaunchOptionsKey: Any]?
    ) -> [UIApplication.LaunchOptionsKey: Any]? {
        UNUserNotificationCenter.current().delegate = self
        var sanitized = options
        if let url = options?[.url] as? URL, owns(url) {
            sanitized?.removeValue(forKey: .url)
        }
        sanitized?.removeValue(forKey: .remoteNotification)
        return sanitized
    }

    private func owns(_ url: URL) -> Bool {
        switch url.scheme?.lowercased() {
        case "om", "roamie": return true
        default: return false
        }
    }

    public func open(_ url: URL) -> Bool {
        guard owns(url) else { return false }
        _ = AppEntries.shared.open(url)
        return true
    }

    public func registered(_ token: Data) {
        guard let notifications else { return }
        Task { await notifications.registered(deviceToken: token) }
    }

    public func registrationFailed() { notifications?.registrationFailed() }

    public nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter,
        willPresent notification: UNNotification
    ) async -> UNNotificationPresentationOptions {
        guard let hint = NotificationHint.read(notification.request.content.userInfo) else { return [] }
        if await notifications?.confirmIfVisible(hint) == true { return [] }
        return NotificationHint.isVerification(hint) ? [.banner, .list] : [.banner, .list, .sound]
    }

    public nonisolated func userNotificationCenter(
        _ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse
    ) async {
        guard response.actionIdentifier == UNNotificationDefaultActionIdentifier,
              let hint = NotificationHint.read(response.notification.request.content.userInfo) else { return }
        await AppEntries.shared.openNotification(hint)
    }
}
