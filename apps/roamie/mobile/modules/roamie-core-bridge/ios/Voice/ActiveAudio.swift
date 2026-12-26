// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import o_machine_roamie_ffi

enum CallPhase {
    case idle
    case starting
    case active
    case muted
}

@MainActor
final class HandsFreeCall {
    let id = UUID()
    let session: SessionHandle
    let captureOperation: String
    var capture: SpeechCapture?
    var observation: CaptureObservation?
    var recognitionOperation: String?
    var recognitionTask: Task<Void, Never>?
    let playback = CallPlayback()
    let diagnostics: CallDiagnostics
    var playbackOperation: String?
    var playbackTask: Task<Void, Never>?
    var playing = false
    var silenced = false

    init(session: SessionHandle, captureOperation: String, diagnostics: CallDiagnostics) {
        self.session = session
        self.diagnostics = diagnostics
        self.captureOperation = captureOperation
    }

    func cancelPlayback() {
        playback.finish()
        playbackTask?.cancel()
        playbackTask = nil
        playbackOperation = nil
        playing = false
    }

    func cancelAll() {
        silenced = true
        capture?.discard()
        recognitionTask?.cancel()
        recognitionTask = nil
        recognitionOperation = nil
        cancelPlayback()
    }
}

@MainActor
final class HoldRecording {
    let id = UUID()
    let session: SessionHandle
    let operation: String
    let recordingId: String
    var capture: SpeechCapture?
    var observation: CaptureObservation?
    var task: Task<Void, Never>?
    var silenced = false

    init(session: SessionHandle, operation: String, recordingId: String) {
        self.session = session
        self.operation = operation
        self.recordingId = recordingId
    }

    func cancelAll() {
        silenced = true
        capture?.discard()
        task?.cancel()
        task = nil
    }
}

@MainActor
final class ManualPlayback {
    let id = UUID()
    let session: SessionHandle
    let operation: String
    var playing = false
    var task: Task<Void, Never>?
    var silenced = false

    init(session: SessionHandle, operation: String, playing: Bool = false, task: Task<Void, Never>? = nil) {
        self.session = session
        self.operation = operation
        self.playing = playing
        self.task = task
    }

    func cancelAll() {
        silenced = true
        playing = false
        task?.cancel()
        task = nil
    }
}

@MainActor
final class VoicePreview {
    let id = UUID()
    let session: SessionHandle
    let owner: String
    var playing = false
    var task: Task<Void, Never>?
    var silenced = false

    init(session: SessionHandle, owner: String) {
        self.session = session
        self.owner = owner
    }

    func cancelAll() {
        silenced = true
        playing = false
        task?.cancel()
        task = nil
    }
}

@MainActor
enum ActiveAudio {
    case handsFree(HandsFreeCall)
    case hold(HoldRecording)
    case playback(ManualPlayback)
    case preview(VoicePreview)

    var id: UUID {
        switch self {
        case .handsFree(let call): call.id
        case .hold(let hold): hold.id
        case .playback(let playback): playback.id
        case .preview(let preview): preview.id
        }
    }

    var session: SessionHandle {
        switch self {
        case .handsFree(let call): call.session
        case .hold(let hold): hold.session
        case .playback(let playback): playback.session
        case .preview(let preview): preview.session
        }
    }

    var failureOperation: String? {
        switch self {
        case .handsFree(let call): call.captureOperation
        case .hold(let hold): hold.operation
        case .playback(let playback): playback.operation
        case .preview: nil
        }
    }

    var isHandsFree: Bool {
        if case .handsFree = self { return true }
        return false
    }

    var isPreview: Bool {
        if case .preview = self { return true }
        return false
    }

    var previewOwner: String? {
        if case .preview(let preview) = self { return preview.owner }
        return nil
    }

    var recordingId: String? {
        if case .hold(let hold) = self { return hold.recordingId }
        return nil
    }

    var observation: CaptureObservation? {
        switch self {
        case .handsFree(let call): call.observation
        case .hold(let hold): hold.observation
        case .playback, .preview: nil
        }
    }

    var playing: Bool {
        switch self {
        case .handsFree(let call): call.playing
        case .playback(let playback): playback.playing
        case .preview(let preview): preview.playing
        case .hold: false
        }
    }

    func cancelAll() {
        switch self {
        case .handsFree(let call): call.cancelAll()
        case .hold(let hold): hold.cancelAll()
        case .playback(let playback): playback.cancelAll()
        case .preview(let preview): preview.cancelAll()
        }
    }
}
