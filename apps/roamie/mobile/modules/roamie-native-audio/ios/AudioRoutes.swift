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
    private(set) var available: [AudioRoute] = []
    private(set) var current = "auto"
    var onChange: (() -> Void)?
    var onInterruption: (() -> Void)?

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
        }
        let id = UUID()
        activation = id
        observe(id)
    }

    func select(_ id: String) throws {
        guard available.contains(where: { $0.id == id }) else {
            throw AudioFailure.unavailable
        }
        if activated, mode?.recordsInput == true {
            try apply(id)
            output.select(id, accessoryConnected: accessoryConnected)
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
        if session.preferredInput?.uid != input?.uid { try session.setPreferredInput(input) }
        try session.overrideOutputAudioPort(id == "speaker" ? .speaker : .none)
        // A temporary override yields to newly connected private accessories.
        if id == "auto", mode == .call, session.currentRoute.outputs.first?.portType == .builtInReceiver {
            try? session.overrideOutputAudioPort(.speaker)
        }
        refresh()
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
        let currentInput = session.currentRoute.inputs.first?.uid
        let currentOutput = session.currentRoute.outputs.first?.portType
        if currentOutput == .builtInSpeaker { current = "speaker" }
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
            if currentInput == input.uid && currentOutput != .builtInSpeaker { current = id }
        }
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
                    case .oldDeviceUnavailable, .noSuitableRouteForCategory: self?.interruptIfActive(id)
                    default: self?.refresh()
                    }
                }
            }
        ]
    }

    private func interruptIfActive(_ id: UUID) {
        if activation == id { onInterruption?() }
    }

    func release(reset: Bool) {
        let wasCall = mode == .call
        activation = nil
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
