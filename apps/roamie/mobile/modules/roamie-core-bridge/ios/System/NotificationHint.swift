// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation

/// A size and format check for OS callbacks. Rust authenticates the contents
/// and determines the actual recipient when the application is in the foreground.
enum NotificationHint {
    static func isVerification(_ hint: String) -> Bool {
        hint.hasPrefix("c1.")
    }

    static func read(_ info: [AnyHashable: Any]) -> String? {
        guard let value = info["roamie_hint"] as? String, value.utf8.count <= 112 else { return nil }
        let parts = value.split(separator: ".", omittingEmptySubsequences: false)
        guard parts.count == 3, parts[1].utf8.count == 22 else { return nil }
        switch (parts[0], parts[2].utf8.count) {
        case ("c1", 43), ("n1", 86): break
        default: return nil
        }
        let valid = parts.dropFirst().allSatisfy { field in
            field.utf8.allSatisfy { byte in
                (48...57).contains(byte) || (65...90).contains(byte) || (97...122).contains(byte)
                    || byte == 45 || byte == 95
            }
        }
        return valid ? value : nil
    }
}
