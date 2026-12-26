// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

#if os(iOS)
import AVFAudio
import Foundation
import UIKit

/// Translate Apple's session and transient hardware identifiers at the edge.
@MainActor
final class AppleAudioSession: AudioSession {
    private let session = AVAudioSession.sharedInstance()
    private var observers: [NSObjectProtocol] = []
    private var inputs: [String: AVAudioSessionPortDescription] = [:]
    private var portIDs: [String: String] = [:]
    private var mode: AudioRouteMode?

    func activate(_ mode: AudioRouteMode, notify: @escaping @MainActor (SessionEvent) -> Void) throws {
        switch mode {
        case .call:
            guard session.recordPermission == .granted else { throw AudioDeviceFailure.unavailable }
            try session.setCategory(.playAndRecord, mode: .voiceChat)
            try? session.setPreferredIOBufferDuration(0.02)
        case .holdCapture:
            guard session.recordPermission == .granted else { throw AudioDeviceFailure.unavailable }
            // .default does not implicitly enable Bluetooth HFP like .voiceChat does.
            #if compiler(>=6.2)
            let bluetoothInput: AVAudioSession.CategoryOptions = .allowBluetoothHFP
            #else
            let bluetoothInput: AVAudioSession.CategoryOptions = .allowBluetooth
            #endif
            try session.setCategory(.playAndRecord, mode: .default, options: [bluetoothInput])
            try? session.setPreferredIOBufferDuration(0.02)
        case .mediaPlayback:
            // Manual readings and previews must not open a hardware input.
            try session.setCategory(.playback, mode: .spokenAudio)
        }
        try session.setActive(true)
        self.mode = mode
        observe(notify)
    }

    func ports() -> AudioPorts {
        inputs.removeAll()
        var choices: [AudioRoute] = []
        for input in session.availableInputs ?? [] {
            let kind: String
            switch input.portType {
            case .builtInMic:
                inputs["speaker"] = input
                inputs["earpiece"] = input
                continue
            case .bluetoothHFP, .bluetoothLE: kind = "bluetooth"
            case .headsetMic, .usbAudio, .lineIn: kind = "wired"
            case .carAudio: kind = "external"
            default: continue
            }
            let id = portIDs[input.uid] ?? UUID().uuidString
            portIDs[input.uid] = id
            inputs[id] = input
            choices.append(AudioRoute(id: id, name: kind))
        }
        let current = session.currentRoute
        let outputs = current.outputs.map { port -> AudioRoute in
            let kind: String
            switch port.portType {
            case .builtInSpeaker: return AudioRoute(id: "speaker", name: "speaker")
            case .builtInReceiver: return AudioRoute(id: "earpiece", name: "earpiece")
            case .bluetoothHFP, .bluetoothLE, .bluetoothA2DP: kind = "bluetooth"
            case .headphones, .usbAudio, .lineOut: kind = "wired"
            case .carAudio, .airPlay, .HDMI, .displayPort: kind = "external"
            default: return AudioRoute(id: "auto", name: "unknown")
            }
            // Output-only headphones can use the built-in microphone.
            return choices.first { $0.name == kind && inputs[$0.id]?.uid == current.inputs.first?.uid }
                ?? AudioRoute(id: "auto", name: kind)
        }
        let receiver = UIDevice.current.userInterfaceIdiom == .phone && inputs["earpiece"] != nil
        return AudioPorts(accessories: choices, outputs: outputs, hasReceiver: receiver)
    }

    func route(inputID: String?, speaker: Bool) throws {
        let input = inputID.flatMap { inputs[$0] }
        if !speaker { try session.overrideOutputAudioPort(.none) }
        if session.preferredInput?.uid != input?.uid { try session.setPreferredInput(input) }
        if speaker { try session.overrideOutputAudioPort(.speaker) }
    }

    private func observe(_ notify: @escaping @MainActor (SessionEvent) -> Void) {
        let center = NotificationCenter.default
        observers = [
            center.addObserver(forName: AVAudioSession.interruptionNotification, object: session, queue: .main) {
                notification in
                guard let raw = notification.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt,
                      AVAudioSession.InterruptionType(rawValue: raw) == .began else { return }
                MainActor.assumeIsolated { notify(.interrupted) }
            },
            center.addObserver(forName: AVAudioSession.mediaServicesWereResetNotification, object: session, queue: .main) {
                _ in MainActor.assumeIsolated { notify(.interrupted) }
            },
            center.addObserver(forName: AVAudioSession.routeChangeNotification, object: session, queue: .main) {
                notification in
                let raw = notification.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt
                let reason = raw.flatMap(AVAudioSession.RouteChangeReason.init)
                let event: SessionEvent = switch reason {
                case .oldDeviceUnavailable: .removed
                case .noSuitableRouteForCategory: .unavailable
                default: .changed
                }
                Task { @MainActor in notify(event) }
            }
        ]
    }

    func release(reset: Bool) {
        observers.forEach(NotificationCenter.default.removeObserver)
        observers.removeAll()
        if reset { portIDs.removeAll() }
        if let mode {
            if mode.recordsInput { try? session.setPreferredInput(nil) }
            try? session.setActive(false, options: .notifyOthersOnDeactivation)
        }
        mode = nil
        inputs.removeAll()
    }
}
#endif
