// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation

/// The share sheet can background the app and replace the runtime session.
/// Only the same pairing may see the in-memory trace after that transition.
@MainActor
final class CallDiagnostics {
    enum Event: String {
        case start, ready, speech, transcribing, noTranscript = "no_transcript", waiting, reply, synthesizing
        case audioReady = "audio_ready", playing, paused, resumed, interrupted, finished
        case readingFailed = "reading_failed", route, output, outputLost = "output_lost"
        case muted, unmuted, suspended, ended, failed
    }

    private var pairingInstance: String?
    private let startedAt = DispatchTime.now().uptimeNanoseconds
    private var entries: [(elapsedMs: UInt64, event: Event, category: String?)] = []

    /// Start timing before the permission prompt. No export until the owner is known.
    func bindToPairing(_ instance: String) {
        precondition(pairingInstance == nil)
        pairingInstance = instance
    }

    func record(_ event: Event, category: String? = nil) {
        let safeCategory: String? = switch category {
        case nil: nil
        case "speaker", "earpiece", "wired", "bluetooth", "external", "auto": category
        default: "unknown"
        }
        let previous = event == .route || event == .output
            ? entries.last { $0.event == event || $0.event == .audioReady || $0.event == .unmuted }
            : entries.last
        if previous?.event == event, previous?.category == safeCategory { return }
        if entries.count == 64 { entries.removeFirst() }
        entries.append(((DispatchTime.now().uptimeNanoseconds - startedAt) / 1_000_000, event, safeCategory))
    }

    func summary(for instance: String) -> String {
        guard instance == pairingInstance, !entries.isEmpty else { return "" }
        return "\nVoice (ms from call start)\n" + entries.map {
            "\($0.elapsedMs) \($0.event.rawValue)" + ($0.category.map { " " + $0 } ?? "")
        }.joined(separator: "\n")
    }
}
