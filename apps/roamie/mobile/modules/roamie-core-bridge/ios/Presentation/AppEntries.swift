// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import UIKit
import o_machine_roamie_ffi

/// The delegate can receive an entry before React mounts. Keep the actual
/// invitation and notification outside the view tree. Consume confirmations once.
@MainActor
final class AppEntries {
    static let shared = AppEntries()
    enum Conversation {
        case notification(String)
        case progress(String)

        var kind: String {
            switch self {
            case .notification: "notification"
            case .progress: "progress"
            }
        }
    }

    private enum Entry {
        case pair(String)
        case conversation(Conversation)
        case unavailable
    }

    private var queue: [Entry] = []
    private var link: (id: String, value: String)?
    private var invitation: (id: String, value: String)?
    private var previewing = false
    private var conversation: (id: String, entry: Conversation)?
    private var share: PendingShare?
    private var claiming = false
    private var checkShares = true
    var onChange: (() -> Void)?

    func open(_ url: URL) -> Bool {
        if url.scheme?.lowercased() == "roamie" {
            if let reference = ConversationProgress.reference(in: url) {
                append(.conversation(.progress(reference)))
            } else {
                append(.unavailable)
            }
            return true
        }
        guard url.scheme?.lowercased() == "om" else { return false }
        let ticket = url.absoluteString
        guard ticket.hasPrefix("om://p/"), ticket.utf8.count <= 16_384 else {
            append(.unavailable)
            return true
        }
        append(.pair(ticket))
        return true
    }

    func openNotification(_ hint: String) { append(.conversation(.notification(hint))) }

    func foreground() {
        checkShares = true
        onChange?()
    }

    private func append(_ item: Entry) {
        guard queue.count < 4 else { return }
        queue.append(item)
        onChange?()
    }

    func next(media: PrivateMedia) async throws -> [String: Any]? {
        if let share { return share.display }
        if let conversation { return ["kind": conversation.entry.kind, "id": conversation.id] }
        if let link { return ["kind": "pair", "id": link.id] }
        guard !claiming else { return nil }
        if !queue.isEmpty {
            switch queue.removeFirst() {
            case .pair(let ticket):
                let id = localIdentifier()
                link = (id, ticket)
                return ["kind": "pair", "id": id]
            case .conversation(let entry):
                let id = localIdentifier()
                conversation = (id, entry)
                return ["kind": entry.kind, "id": id]
            case .unavailable: return ["kind": "unavailable"]
            }
        }
        guard checkShares else { return nil }
        checkShares = false
        claiming = true
        defer { claiming = false }
        share = try await media.claimShare()
        if share != nil { checkShares = true }
        return share?.display
    }

    func takeShare(_ id: String) throws -> PendingShare {
        guard let current = share, current.id == id else { throw HostFailure.staleOperation }
        share = nil
        return current
    }

    func takeConversation(_ id: String) throws -> Conversation {
        guard let item = conversation, item.id == id else { throw HostFailure.staleOperation }
        conversation = nil
        return item.entry
    }

    func preview(source: String, entry: String?, presenter: UIViewController) async throws -> [String: Any]? {
        guard !previewing else { throw HostFailure.staleOperation }
        previewing = true
        defer { previewing = false }
        let raw: String?
        switch source {
        case "paste":
            let pasteboard = UIPasteboard.general
            raw = pasteboard.numberOfItems == 1 ? pasteboard.string : nil
        case "scan":
            guard let code = try await PairingScanner.scan(from: presenter) else { return nil }
            raw = code
        case "link":
            guard let item = link, item.id == entry else { throw HostFailure.staleOperation }
            raw = item.value
            link = nil
        default: throw HostFailure.unavailable
        }
        guard let value = raw?.trimmingCharacters(in: .whitespacesAndNewlines),
              value.utf8.count <= 16_384 else { throw HostFailure.invalidPairingTicket }
        let preview = try previewPairing(uri: value, nowMs: Int64(Date().timeIntervalSince1970 * 1000))
        let id = localIdentifier()
        invitation = (id, value)
        return ["id": id, "machine_id": preview.machineId, "expires_at_ms": preview.expiresAtMs]
    }

    func takeInvitation(_ id: String) throws -> String {
        guard let item = invitation, item.id == id else { throw HostFailure.staleOperation }
        invitation = nil
        return item.value
    }
}
