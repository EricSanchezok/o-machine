// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import UserNotifications

/// Synchronous, local and credential-free. Rebuild the visible notice from
/// fixed strings and retain only the single opaque hint used on an explicit tap.
final class NotificationService: UNNotificationServiceExtension {
    override func didReceive(_ request: UNNotificationRequest,
                             withContentHandler contentHandler: @escaping (UNNotificationContent) -> Void) {
        let notice = UNMutableNotificationContent()
        notice.title = "Roamie"
        notice.body = SystemText.notification
        if let hint = NotificationHint.read(request.content.userInfo) {
            notice.userInfo = ["roamie_hint": hint]
            if NotificationHint.isVerification(hint) {
                notice.body = SystemText.notificationVerification
            } else {
                notice.sound = .default
            }
        }
        contentHandler(notice)
    }
}
