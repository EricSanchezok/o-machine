// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation

enum SessionEvent { case changed, removed, unavailable, interrupted }

@MainActor
protocol AudioSession: AnyObject {
    func activate(_ mode: AudioRouteMode, notify: @escaping @MainActor (SessionEvent) -> Void) throws
    func ports() -> AudioPorts
    func route(inputID: String?, speaker: Bool) throws
    func release(reset: Bool)
}

struct AudioPorts {
    let accessories: [AudioRoute]
    let outputs: [AudioRoute]
    let hasReceiver: Bool

    var accessoryConnected: Bool { !accessories.isEmpty || outputs.contains(where: \.isAccessory) }

    var choices: [AudioRoute] {
        var result = [AudioRoute(id: "auto", name: "auto"), AudioRoute(id: "speaker", name: "speaker")]
        if hasReceiver && !accessoryConnected {
            result.append(AudioRoute(id: "earpiece", name: "earpiece"))
        }
        return result + accessories
    }
}

/// A route request sets a preference. Only the actual outputs permit playback.
@MainActor
final class AudioRoutes {
    private let session: any AudioSession
    private var activation: UUID?
    private var choice = CallOutput()
    private var mode: AudioRouteMode?
    private var ports = AudioPorts(accessories: [], outputs: [], hasReceiver: false)
    private var recoveryAttempted = false
    private(set) var available: [AudioRoute] = []
    private(set) var currentID = "auto"
    var onChange: (() -> Void)?
    var onInterruption: ((AudioInterruption) -> Void)?

    init(session: any AudioSession) { self.session = session }

    func activate(mode: AudioRouteMode) throws {
        self.mode = mode
        let id = UUID()
        activation = id
        try session.activate(mode) { [weak self] event in
            guard let self, self.activation == id else { return }
            self.changed(event)
        }
        guard mode.isCall else { return }
        refresh()
        let preferred = try choice.resume(available: available, accessoryConnected: ports.accessoryConnected)
        try apply(preferred)
        onChange?()
    }

    func select(_ id: String) throws {
        if mode == .call { refresh() }
        guard available.contains(where: { $0.id == id }) else { throw CallOutputLost() }
        choice.select(id, accessoryConnected: ports.accessoryConnected)
        recoveryAttempted = false
        if mode == .call { try apply(id) } else { currentID = id }
        onChange?()
    }

    var currentCategory: String {
        if mode == .call { return ports.outputs.first?.name ?? "unknown" }
        return available.first { $0.id == currentID }?.name ?? "auto"
    }

    var outputReady: Bool {
        mode != .call || (!ports.outputs.isEmpty && ports.outputs.allSatisfy(choice.accepts))
    }

    private func apply(_ id: String) throws {
        do {
            if id == "auto" {
                // Clear the old override before inspecting the new destination.
                // A receiver can be transient while Bluetooth is reconnecting.
                let input = ports.accessories.count == 1 ? ports.accessories.first?.id : nil
                try session.route(inputID: input, speaker: false)
                refresh()
                if choice.usesAutomaticSpeaker && ports.outputs.first?.name == "earpiece" {
                    try session.route(inputID: nil, speaker: true)
                }
            } else {
                try session.route(inputID: id, speaker: id == "speaker")
            }
        } catch { throw CallOutputLost() }
        refresh()
    }

    private func refresh() {
        ports = session.ports()
        available = ports.choices
        currentID = ports.outputs.first?.id ?? "auto"
        if ports.accessoryConnected { choice.observeAccessory() }
        if outputReady { recoveryAttempted = false }
    }

    // Hardware may clear a speaker override while the input graph reconfigures.
    // Bound the correction to one request per mismatch, never per notification.
    func verifyOutput() -> Bool {
        guard mode == .call else { return true }
        refresh()
        if !outputReady && !recoveryAttempted {
            recoveryAttempted = true
            if choice.preferred == "speaker" {
                try? session.route(inputID: "speaker", speaker: true)
            } else if choice.usesAutomaticSpeaker && ports.outputs.first?.name == "earpiece" {
                try? session.route(inputID: nil, speaker: true)
            } else if choice.preferred == "auto", ports.accessories.count == 1 {
                try? session.route(inputID: ports.accessories[0].id, speaker: false)
            }
            refresh()
        }
        return outputReady
    }

    private func changed(_ event: SessionEvent) {
        switch event {
        case .interrupted: onInterruption?(.system)
        case .unavailable: onInterruption?(.outputLost)
        case .removed, .changed:
            guard mode == .call else {
                if event == .removed { onInterruption?(.outputLost) }
                return
            }
            refresh()
            if event == .removed {
                do { _ = try choice.resume(available: available, accessoryConnected: ports.accessoryConnected) }
                catch { onInterruption?(.outputLost); return }
            }
            _ = verifyOutput()
            onChange?()
        }
    }

    func release(reset: Bool) {
        let preserveSelection = mode == .call && !reset
        activation = nil
        recoveryAttempted = false
        mode = nil
        session.release(reset: reset)
        if reset { choice = CallOutput() }
        if !preserveSelection {
            available = []
            currentID = "auto"
            if reset { onChange?() }
        }
    }
}
