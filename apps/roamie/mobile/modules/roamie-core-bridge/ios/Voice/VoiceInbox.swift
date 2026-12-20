// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import o_machine_roamie_ffi

/// A native audio callback cannot wait for the session worker that invoked it.
/// Commands, callbacks and hardware signals share the same ordering point.
final class VoiceInbox: AudioSink {
    typealias Work = @MainActor @Sendable () async -> Void
    enum Event: Sendable {
        case effect(AudioRequest)
        case work(Work)
    }

    let events: AsyncStream<Event>
    private let input: AsyncStream<Event>.Continuation

    init() {
        (events, input) = AsyncStream.makeStream()
    }

    func dispatch(request: AudioRequest) throws {
        guard case .enqueued = input.yield(.effect(request)) else { throw AudioFailure.Unavailable }
    }

    func enqueue(_ work: @escaping Work) {
        input.yield(.work(work))
    }

    func submit(_ work: @escaping @MainActor @Sendable () async throws -> Void) async throws {
        try await withCheckedThrowingContinuation { result in
            let accepted = input.yield(.work {
                do {
                    try await work()
                    result.resume()
                } catch { result.resume(throwing: error) }
            })
            if case .terminated = accepted { result.resume(throwing: HostFailure.closed) }
        }
    }

    func close() { input.finish() }
}

/// JS can release a recording while a permission prompt or service lookup is pending.
final class RecordingIntent: @unchecked Sendable {
    private let lock = NSLock()
    private var requested: String?

    func update(_ id: String, active: Bool) {
        lock.withLock {
            if active { requested = id }
            else if requested == id { requested = nil }
        }
    }

    func isRequested(_ id: String) -> Bool { lock.withLock { !id.isEmpty && requested == id } }
    @discardableResult
    func clear(_ id: String? = nil) -> String? {
        lock.withLock {
            if let id, requested != id { return nil }
            defer { requested = nil }
            return requested
        }
    }
}
