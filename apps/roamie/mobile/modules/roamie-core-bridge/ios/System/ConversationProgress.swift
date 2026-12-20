// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation

/// Shared with WidgetKit. This is the entire public display record.
struct ConversationProgress: Codable, Equatable, Sendable {
    static let kind = "dev.omachine.roamie.progress"
    private static let linkPrefix = "roamie://progress/"
    let reference: String
    let observed: Date
    let expiry: Date
    let running: Bool

    // A long-disconnected app cannot claim ongoing work.
    var freshUntil: Date { min(expiry, observed.addingTimeInterval(120)) }

    var url: URL? { URL(string: Self.linkPrefix + reference) }

    static func reference(in url: URL) -> String? {
        let link = url.absoluteString
        guard link.hasPrefix(linkPrefix) else { return nil }
        let reference = String(link.dropFirst(linkPrefix.count))
        guard reference.utf8.count == 32, reference.utf8.allSatisfy({
            (48...57).contains($0) || (97...102).contains($0)
        }) else { return nil }
        return reference
    }

    static func read(from defaults: UserDefaults?, at date: Date) -> Self? {
        guard let data = defaults?.data(forKey: kind),
              let card = try? JSONDecoder().decode(Self.self, from: data),
              card.observed <= date, date < card.expiry,
              let url = card.url, reference(in: url) == card.reference else { return nil }
        return card
    }

    static func write(_ card: Self?, to defaults: UserDefaults?) {
        guard let card, let data = try? JSONEncoder().encode(card) else {
            defaults?.removeObject(forKey: kind)
            return
        }
        defaults?.set(data, forKey: kind)
    }
}

#if os(iOS) && !targetEnvironment(macCatalyst)
import ActivityKit

struct ProgressAttributes: ActivityAttributes, Sendable {
    struct ContentState: Codable, Hashable, Sendable {
        let observed: Date
    }
    let reference: String
    let expiry: Date
}
#endif
