// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation

@main
enum ProgressProbe {
    static func main() throws {
        let suite = "dev.omachine.roamie.progress-test." + UUID().uuidString
        let preferences = UserDefaults(suiteName: suite)!
        defer { preferences.removePersistentDomain(forName: suite) }
        let reference = String(repeating: "abc123ef", count: 4)
        let now = Date(timeIntervalSince1970: 1000)
        let card = ConversationProgress(reference: reference, observed: now,
                                        expiry: now.addingTimeInterval(180), running: true)
        let link = card.url!.absoluteString
        precondition(ConversationProgress.reference(in: card.url!) == reference)
        for bad in [link + "/", link + "?extra=1", link + "#detail", link.uppercased(),
                    String(link.dropLast()), link + "a", "roamie://other/" + reference] {
            precondition(ConversationProgress.reference(in: URL(string: bad)!) == nil)
        }
        ConversationProgress.write(card, to: preferences)
        let saved = preferences.data(forKey: ConversationProgress.kind)!
        let keys = try JSONSerialization.jsonObject(with: saved) as! [String: Any]
        precondition(Set(keys.keys) == ["reference", "observed", "expiry", "running"])
        func read(_ delta: TimeInterval) -> ConversationProgress? {
            ConversationProgress.read(from: preferences, at: now.addingTimeInterval(delta))
        }
        precondition(read(-1) == nil && read(0) == card && read(179) == card && read(180) == nil)
        precondition(card.freshUntil == now.addingTimeInterval(120))
        let short = ConversationProgress(reference: reference, observed: now, expiry: now.addingTimeInterval(10),
                                         running: true)
        precondition(short.freshUntil == short.expiry)
        preferences.set(Data("invalid".utf8), forKey: ConversationProgress.kind)
        precondition(read(0) == nil)
        ConversationProgress.write(card, to: preferences)
        ConversationProgress.write(nil, to: preferences)
        precondition(read(0) == nil && preferences.data(forKey: ConversationProgress.kind) == nil)
        print("Progress projection, time bounds and link validation passed")
    }
}
