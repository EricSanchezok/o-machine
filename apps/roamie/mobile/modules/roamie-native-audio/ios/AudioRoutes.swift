// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import AVFAudio
import Foundation
import UIKit

/// Keep device identifiers private. The UI selects from a transient set of ports.
@MainActor
final class AudioRoutes {
    private let session = AVAudioSession.sharedInstance()
    private var observers: [NSObjectProtocol] = []
    private var inputs: [String: AVAudioSessionPortDescription] = [:]
    private var portIDs: [String: String] = [:]
    private var activation: UUID?
    private var output = CallOutput()
    private var mode: AudioRouteMode?
    private var activated = false
    private var lastAccessoryConnected = false
    private var recoveryAvailable = false
    private(set) var available: [AudioRoute] = []
    private(set) var current = "auto"
    var onChange: (() -> Void)?
    var onInterruption: ((AudioInterruption) -> Void)?

    func activate(mode: AudioRouteMode) throws {
        self.mode = mode
        switch mode {
        case .call:
            guard session.recordPermission == .granted else { throw AudioFailure.unavailable }
            try session.setCategory(.playAndRecord, mode: .voiceChat)
            try? session.setPreferredIOBufferDuration(0.02)
        case .holdCapture:
            guard session.recordPermission == .granted else { throw AudioFailure.unavailable }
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
        activated = true
        refresh()
        if mode.isCall {
            let preferred = try output.resume(available: available, accessoryConnected: accessoryConnected)
            try apply(preferred)
            recoveryAvailable = output.usesAutomaticSpeaker
        }
        let id = UUID()
        activation = id
        observe(id)
    }

    func select(_ id: String) throws {
        guard available.contains(where: { $0.id == id }) else {
            throw CallOutputLost()
        }
        if activated, mode?.recordsInput == true {
            output.select(id, accessoryConnected: accessoryConnected)
            try apply(id)
            recoveryAvailable = output.usesAutomaticSpeaker
        } else {
            output.select(id, accessoryConnected: lastAccessoryConnected)
            current = id
            onChange?()
        }
    }

    private var accessoryConnected: Bool {
        session.currentRoute.outputs.contains {
            $0.portType != .builtInReceiver && $0.portType != .builtInSpeaker
        }
    }

    private func apply(_ id: String) throws {
        let input = inputs[id]
        do {
            if session.preferredInput?.uid != input?.uid { try session.setPreferredInput(input) }
            try session.overrideOutputAudioPort(id == "speaker" ? .speaker : .none)
            // A temporary override yields to newly connected private accessories.
            if output.usesAutomaticSpeaker, mode == .call, !accessoryConnected,
               session.currentRoute.outputs.first?.portType == .builtInReceiver {
                try session.overrideOutputAudioPort(.speaker)
            }
        } catch { throw CallOutputLost() }
        refresh()
    }

    /// Wired headphones may still use the built-in microphone. Identify the
    /// destination from the output port before matching any selectable input.
    private func destination(_ port: AVAudioSessionPortDescription) -> AudioRoute {
        let name: String
        switch port.portType {
        case .builtInSpeaker: return AudioRoute(id: "speaker", name: "speaker")
        case .builtInReceiver: return AudioRoute(id: "earpiece", name: "earpiece")
        case .bluetoothHFP, .bluetoothLE, .bluetoothA2DP: name = "bluetooth"
        case .headphones, .usbAudio, .lineOut: name = "wired"
        default: return AudioRoute(id: "auto", name: "unknown")
        }
        let activeInput = session.currentRoute.inputs.first?.uid
        return available.first { $0.name == name && inputs[$0.id]?.uid == activeInput }
            ?? AudioRoute(id: "auto", name: name)
    }

    var outputName: String? { session.currentRoute.outputs.first.map(destination)?.name }

    var outputReady: Bool {
        guard mode == .call else { return true }
        let outputs = session.currentRoute.outputs
        return !outputs.isEmpty && outputs.allSatisfy { output.accepts(destination($0)) }
    }

    // Enabling voice processing can change the port after session activation.
    // One retry is safe only for the automatic receiver-to-speaker correction.
    func recoverAutomaticSpeaker() {
        guard mode == .call, recoveryAvailable, output.usesAutomaticSpeaker,
              !accessoryConnected, session.currentRoute.outputs.first?.portType == .builtInReceiver else { return }
        recoveryAvailable = false
        // A failed request still goes through the bounded actual-route check.
        try? session.overrideOutputAudioPort(.speaker)
    }

    private func refresh() {
        inputs.removeAll()
        available = []
        current = "auto"
        defer { onChange?() }
        guard activated, mode?.recordsInput == true else { return }
        let connected = accessoryConnected
        lastAccessoryConnected = connected
        if mode == .call && connected { output.observeAccessory() }
        available = [AudioRoute(id: "auto", name: "auto"), AudioRoute(id: "speaker", name: "speaker")]
        for input in session.availableInputs ?? [] {
            let kind: String
            switch input.portType {
            case .builtInMic:
                inputs["speaker"] = input
                guard UIDevice.current.userInterfaceIdiom == .phone else { continue }
                kind = "earpiece"
            case .bluetoothHFP, .bluetoothLE: kind = "bluetooth"
            case .headsetMic, .usbAudio, .lineIn: kind = "wired"
            default: continue
            }
            let id = kind == "earpiece" ? kind : portIDs[input.uid] ?? UUID().uuidString
            portIDs[input.uid] = id
            inputs[id] = input
            available.append(AudioRoute(id: id, name: kind))
        }
        current = session.currentRoute.outputs.first.map(destination)?.id ?? "auto"
    }

    private func observe(_ id: UUID) {
        let center = NotificationCenter.default
        observers = [
            center.addObserver(forName: AVAudioSession.interruptionNotification, object: session, queue: .main) {
                [weak self] notification in
                guard let raw = notification.userInfo?[AVAudioSessionInterruptionTypeKey] as? UInt,
                      AVAudioSession.InterruptionType(rawValue: raw) == .began else { return }
                Task { @MainActor in self?.interruptIfActive(id) }
            },
            center.addObserver(forName: AVAudioSession.mediaServicesWereResetNotification, object: session, queue: .main) {
                [weak self] _ in Task { @MainActor in self?.interruptIfActive(id) }
            },
            center.addObserver(forName: AVAudioSession.routeChangeNotification, object: session, queue: .main) {
                [weak self] notification in
                let raw = notification.userInfo?[AVAudioSessionRouteChangeReasonKey] as? UInt
                let reason = raw.flatMap(AVAudioSession.RouteChangeReason.init)
                Task { @MainActor in
                    guard self?.activation == id else { return }
                    switch reason {
                    case .oldDeviceUnavailable, .noSuitableRouteForCategory: self?.interruptIfActive(id, .outputLost)
                    default: self?.refresh()
                    }
                }
            }
        ]
    }

    private func interruptIfActive(_ id: UUID, _ reason: AudioInterruption = .system) {
        if activation == id { onInterruption?(reason) }
    }

    func release(reset: Bool) {
        let wasCall = mode == .call
        activation = nil
        recoveryAvailable = false
        observers.forEach(NotificationCenter.default.removeObserver)
        observers.removeAll()
        if reset {
            portIDs.removeAll()
            output = CallOutput()
            lastAccessoryConnected = false
        }
        if activated {
            activated = false
            if mode?.recordsInput == true { try? session.setPreferredInput(nil) }
            try? session.setActive(false, options: .notifyOthersOnDeactivation)
        }
        mode = nil
        inputs.removeAll()
        if reset || !wasCall {
            available = []
            current = "auto"
            if reset { onChange?() }
        }
    }
}
