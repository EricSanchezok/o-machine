// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import o_machine_roamie_ffi

/// Microphone decisions must survive a busy main actor without waiting for the
/// session inbox. Only the latest change for the current reading can reach the node.
final class CallPlayback: @unchecked Sendable {
    enum Decision: Sendable { case ready, paused, interrupted }

    private let lock = NSLock()
    private var state: Decision?
    private var revision: UInt64 = 0
    @MainActor private var capture: SpeechCapture?
    @MainActor private var appliedRevision: UInt64 = 0
    @MainActor var apply: ((Decision) -> Void)?

    var interrupted: Bool { lock.withLock { state == .interrupted } }

    @MainActor init() {}

    @MainActor func prepare(_ capture: SpeechCapture) -> Bool {
        lock.withLock {
            guard state == nil, capture.preparePlayback() else { return false }
            self.capture = capture
            state = .ready
            return true
        }
    }

    @MainActor func started() {
        guard !interrupted else { return }
        capture?.playbackStarted()
    }

    @discardableResult func update(_ decision: Decision) -> Bool {
        let changed = lock.withLock {
            guard let current = state, current != .interrupted, current != decision else { return false }
            state = decision
            revision &+= 1
            return true
        }
        if changed { DispatchQueue.main.async { [weak self] in self?.applyPending() } }
        return changed
    }

    /// A wave can become ready before the main queue processes the microphone callback.
    /// Apply the latest change once, whichever arrives at the player first.
    @MainActor func applyPending() {
        let (decision, change) = lock.withLock { (state, revision) }
        guard let decision, appliedRevision != change else { return }
        appliedRevision = change
        apply?(decision)
    }

    @MainActor func finish() {
        lock.withLock {
            capture?.playbackFinished()
            capture = nil
            state = nil
            appliedRevision = revision
        }
    }
}
