// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import o_machine_roamie_ffi

/// Keep one live screen cursor. Pagination only changes the historical viewport.
@MainActor
final class BotFocus {
    private struct Selection: Equatable {
        let generation: String
        let bot: String
        let opening: String
    }

    private var selection: Selection?
    private var thread: BotThread?
    private var cursor: BotSubscription?
    private var observing: Task<Void, Never>?
    private var opening: Task<BotThread, Error>?
    private var live: BotTimeline?
    private var history: BotTimeline?
    private var viewport: UInt64 = 0
    var publish: (([String: Any]) -> Void)?

    func active(generation: String, id: String) throws -> BotThread {
        guard let thread, selection?.generation == generation, selection?.bot == id else {
            throw HostFailure.staleOperation
        }
        return thread
    }

    func command(session: SessionHandle, id: String, action: String, argument: String) async throws -> String? {
        let generation = session.id().generation
        let requested = Selection(generation: generation, bot: id, opening: argument)
        if action == "leave" {
            if selection == requested { clear() }
            return nil
        }
        if action == "open" {
            try await open(session: session, requested: requested)
            return nil
        }
        if (action == "earlier" || action == "latest") && selection != requested {
            throw HostFailure.staleOperation
        }
        let current = try active(generation: generation, id: id)
        switch action {
        case "earlier":
            guard let page = history ?? live else { throw HostFailure.unavailable }
            let version = viewport
            let previous = try await current.loadEarlier(snapshot: page, limit: 50)
            let view = try await previous.processView()
            guard viewport == version, thread === current else { throw HostFailure.staleOperation }
            viewport &+= 1
            history = previous
            return view
        case "latest":
            viewport &+= 1
            history = nil
        case "stop": _ = try await current.stop()
        case "close": _ = try await current.closePermanently()
        case "rename": _ = try await current.rename(name: argument)
        case "release": try await current.releaseComposition(revision: argument)
        default: throw HostFailure.unavailable
        }
        return nil
    }

    private func open(session: SessionHandle, requested: Selection) async throws {
        let previous = opening
        clear()
        selection = requested
        let task = Task {
            // The native worker permits a single open Bot. Preserve command order
            // even when a slow directory lookup finishes after a new gesture.
            _ = await previous?.result
            try Task.checkCancellation()
            return try await session.openBot(botId: requested.bot)
        }
        opening = task
        defer { if selection == requested { opening = nil } }
        let next = try await task.value
        guard selection == requested else {
            next.leave()
            throw HostFailure.cancelled
        }
        thread = next
        let stream = next.subscribe()
        cursor = stream
        observing = Task { [weak self] in
            do {
                var snapshot = try await stream.latest()
                while !Task.isCancelled {
                    let timeline = snapshot.connection == .disconnected ? nil : snapshot.timeline
                    let content = try await timeline?.processView()
                    guard self?.selection == requested, !Task.isCancelled else { return }
                    self?.live = timeline
                    self?.update(requested, snapshot: snapshot, content: content)
                    if snapshot.connection == .disconnected { return }
                    snapshot = try await stream.changed()
                }
            } catch {
                guard self?.selection == requested, !Task.isCancelled else { return }
                self?.update(requested, snapshot: nil, content: nil)
            }
        }
    }

    private func update(_ requested: Selection, snapshot: BotThreadSnapshot?, content: String?) {
        var event: [String: Any] = [
            "generation": requested.generation,
            "bot": requested.bot,
            "opening": requested.opening,
            "connection": String(describing: snapshot?.connection ?? .disconnected),
        ]
        if let activity = snapshot?.activity {
            event["name"] = activity.name
            event["status"] = String(describing: activity.status)
        }
        if let content {
            event["timeline"] = content
        } else {
            viewport &+= 1
            live = nil
            history = nil
        }
        publish?(event)
    }

    func clear() {
        selection = nil
        viewport &+= 1
        opening?.cancel()
        observing?.cancel()
        observing = nil
        cursor?.cancel()
        cursor = nil
        thread?.leave()
        thread = nil
        history = nil
        live = nil
    }
}
