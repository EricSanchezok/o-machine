// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import o_machine_roamie_ffi

@MainActor
final class VoiceTurn {
    let id = UUID()
    let session: SessionHandle
    private(set) var operation: String?
    var capture: SpeechCapture?
    var observation: CaptureObservation?
    var playing = false
    let handsFree: Bool
    let recordingId: String?
    var task: Task<Void, Never>?
    var awaitingCapture = false
    private var speechBeforeAdoption = false
    private var endRequested = false
    let previewOwner: String?
    var preview: Bool { previewOwner != nil }

    init(session: SessionHandle, operation: String?, previewOwner: String? = nil,
         handsFree: Bool = false, recordingId: String? = nil) {
        self.handsFree = handsFree
        self.recordingId = recordingId
        self.session = session
        self.operation = operation
        self.previewOwner = previewOwner
    }

    // Both ends of a short answer can arrive while Rust assigns the next
    // capture. A barge-in already announced its start through SpeechDuringPlayback.
    func startSpeech() -> VoiceAction? {
        guard let operation else { return nil }
        if !awaitingCapture { return .speechDetected(operationId: operation) }
        speechBeforeAdoption = true
        return nil
    }

    func endSpeech() -> VoiceAction? {
        guard !endRequested else { return nil }
        endRequested = true
        guard !awaitingCapture, let operation else { return nil }
        return .speechEnded(operationId: operation)
    }

    func adoptCapture(_ id: String) -> [VoiceAction] {
        precondition(awaitingCapture)
        operation = id
        awaitingCapture = false
        var actions: [VoiceAction] = []
        if speechBeforeAdoption { actions.append(.speechDetected(operationId: id)) }
        if endRequested { actions.append(.speechEnded(operationId: id)) }
        return actions
    }
}
