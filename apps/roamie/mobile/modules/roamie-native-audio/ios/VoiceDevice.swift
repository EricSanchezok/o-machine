// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import AVFAudio
import Foundation

/// One graph feeds echo processing with the actual playout signal. A successful
/// interruption stops only the player, preserving the microphone and its lead.
@MainActor
public final class VoiceDevice: VoiceHardware {
    private let routes = AudioRoutes()
    private var engine: AVAudioEngine?
    private var configurationObserver: NSObjectProtocol?
    private var input: Microphone?
    private var output: SpeechOutput?
    public var onChange: (() -> Void)?
    public var onInterruption: (() -> Void)?
    public var availableRoutes: [AudioRoute] { routes.available }
    public var currentRoute: String { routes.current }

    public init() {
        routes.onChange = { [weak self] in self?.onChange?() }
        routes.onInterruption = { [weak self] in self?.onInterruption?() }
    }

    public func start(playing: Bool, mode: AudioRouteMode, onFrame: InputHandler?,
                      onFailure: @escaping @Sendable () -> Void) throws {
        guard engine == nil, mode.recordsInput ? onFrame != nil : (playing && onFrame == nil) else {
            throw AudioFailure.unavailable
        }
        do {
            try routes.activate(mode: mode)
            let engine = AVAudioEngine()
            self.engine = engine
            if let onFrame {
                let node = engine.inputNode
                if mode.isCall { try? node.setVoiceProcessingEnabled(true) }
                input = try Microphone(node: node, onFrame: onFrame, onFailure: onFailure)
            }
            if playing { output = try SpeechOutput(engine: engine) }
            engine.prepare()
            try engine.start()
            configurationObserver = NotificationCenter.default.addObserver(
                forName: .AVAudioEngineConfigurationChange, object: engine, queue: .main
            ) { [weak self, weak engine] _ in
                Task { @MainActor in
                    guard let self, let engine, self.engine === engine, !engine.isRunning else { return }
                    self.onInterruption?()
                }
            }
        } catch {
            stop()
            throw error
        }
    }

    public func select(_ id: String) throws { try routes.select(id) }

    public func play(_ wave: Data, meter: @escaping @MainActor (Double) -> Void) async throws {
        guard let output, engine?.isRunning == true else { throw AudioFailure.interrupted }
        try await output.play(wave, onMeter: meter)
    }

    public func setPlaybackPaused(_ paused: Bool) {
        output?.setPaused(paused)
    }

    public func stopCapture() {
        input?.stop()
        input = nil
    }

    public func stopPlayback() {
        output?.stop()
    }

    public func stop(resetRoute: Bool = false) {
        if let configurationObserver {
            NotificationCenter.default.removeObserver(configurationObserver)
            self.configurationObserver = nil
        }
        input?.stop()
        input = nil
        stopPlayback()
        output = nil
        engine?.stop()
        engine = nil
        routes.release(reset: resetRoute)
    }
}
