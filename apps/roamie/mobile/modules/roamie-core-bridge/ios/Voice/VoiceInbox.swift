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

/// React can release a hold while an OS permission prompt is still visible.
/// Invalidate it synchronously on the calling thread.
final class HoldGesture: @unchecked Sendable {
    private let lock = NSLock()
    private var token: String?

    func set(_ value: String?) { lock.withLock { token = value } }
    func isHeld(_ value: String) -> Bool { lock.withLock { token == value } }
}
