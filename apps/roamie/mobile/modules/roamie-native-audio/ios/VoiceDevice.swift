// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import AVFAudio
import Foundation

/// One graph feeds echo processing with the actual playout signal. A successful
/// interruption stops only the player, preserving the microphone and its lead.
@MainActor
public final class VoiceDevice: VoiceHardware {
    private let routes: AudioRoutes
    private let makeEngine: @MainActor () -> AVAudioEngine
    private var captureHandlers: (frame: InputHandler, failure: @Sendable () -> Void)?
    private var reconfiguration: Task<Void, Never>?
    private var mode: AudioRouteMode?
    private var engine: AVAudioEngine?
    private var configurationObserver: NSObjectProtocol?
    private var input: Microphone?
    private var output: SpeechOutput?
    private var routeCheck: Task<Void, Never>?
    private var pauseRequested = false
    public var onChange: (() -> Void)?
    public var onInterruption: ((AudioInterruption) -> Void)?
    public var availableRoutes: [AudioRoute] { routes.available }
    public var currentRouteID: String { routes.currentID }
    public var outputCategory: String { routes.currentCategory }

    #if os(iOS)
    public convenience init() { self.init(session: AppleAudioSession()) }
    #endif

    init(session: any AudioSession, makeEngine: @escaping @MainActor () -> AVAudioEngine = { AVAudioEngine() }) {
        self.routes = AudioRoutes(session: session)
        self.makeEngine = makeEngine
        routes.onChange = { [weak self] in
            guard let self else { return }
            if self.output?.hasActivePlayback == true { self.checkPlaybackRoute() }
            self.onChange?()
        }
        routes.onInterruption = { [weak self] reason in self?.onInterruption?(reason) }
    }

    public func start(playing: Bool, mode: AudioRouteMode, onFrame: InputHandler?,
                      onFailure: @escaping @Sendable () -> Void) throws {
        guard engine == nil, mode.recordsInput ? onFrame != nil : (playing && onFrame == nil) else {
            throw AudioDeviceFailure.unavailable
        }
        do {
            try routes.activate(mode: mode)
            self.mode = mode
            let engine = makeEngine()
            self.engine = engine
            if let onFrame {
                captureHandlers = (onFrame, onFailure)
                try installInput(on: engine)
            }
            if playing { output = try SpeechOutput(engine: engine) }
            engine.prepare()
            try engine.start()
            configurationObserver = NotificationCenter.default.addObserver(
                forName: .AVAudioEngineConfigurationChange, object: engine, queue: .main
            ) { [weak self, weak engine] _ in
                Task { @MainActor in
                    guard let self, let engine, self.engine === engine, !engine.isRunning else { return }
                    self.restoreGraph(engine)
                }
            }
        } catch {
            stop()
            throw error
        }
    }

    private func installInput(on engine: AVAudioEngine) throws {
        guard let handlers = captureHandlers else { return }
        let node = engine.inputNode
        if mode == .call && !node.isVoiceProcessingEnabled { try? node.setVoiceProcessingEnabled(true) }
        input = try Microphone(node: node, onFrame: handlers.frame, onFailure: handlers.failure)
    }

    // A format change stops the engine but leaves its nodes connected. Rebuild
    // the tap and converter at the new input rate. The source retains unread PCM.
    // https://developer.apple.com/documentation/avfaudio/avaudioengineconfigurationchangenotification
    private func restoreGraph(_ engine: AVAudioEngine) {
        guard reconfiguration == nil else { return }
        output?.setPaused(true)
        input?.stop()
        input = nil
        reconfiguration = Task { [weak self, weak engine] in
            // A system interruption or hangup takes precedence over a port change.
            do { try await Task.sleep(for: .milliseconds(80)) } catch { return }
            guard let self, let engine, self.engine === engine, !Task.isCancelled else { return }
            self.reconfiguration = nil
            do {
                try self.installInput(on: engine)
                engine.prepare()
                try engine.start()
                self.checkPlaybackRoute()
                self.onChange?()
            } catch {
                self.onInterruption?(.system)
            }
        }
    }

    public func select(_ id: String) throws { try routes.select(id) }

    public func play(_ wave: Data, onStart: @escaping @MainActor () -> Void,
                     meter: @escaping @MainActor (Double) -> Void) async throws {
        guard let output else { throw AudioDeviceFailure.interrupted }
        checkPlaybackRoute()
        try await output.play(wave, onStart: onStart, onMeter: meter)
    }

    public func drain() async throws { try await output?.drain() }

    /// Only the microphone owns a tentative pause. Engine and route readiness
    /// independently gate access to the samples.
    private func checkPlaybackRoute() {
        guard let output, let engine else { return }
        if engine.isRunning && routes.verifyOutput() {
            routeCheck?.cancel()
            routeCheck = nil
            output.setPaused(pauseRequested)
            return
        }
        output.setPaused(true)
        guard routeCheck == nil else { return }
        routeCheck = Task { [weak self, weak engine] in
            for _ in 0..<40 {
                do { try await Task.sleep(for: .milliseconds(50)) } catch { return }
                guard let self, let engine, self.engine === engine, !Task.isCancelled else { return }
                if engine.isRunning && self.routes.verifyOutput() {
                    self.routeCheck = nil
                    self.output?.setPaused(self.pauseRequested)
                    self.onChange?()
                    return
                }
            }
            guard let self, let engine, self.engine === engine, !Task.isCancelled else { return }
            self.routeCheck = nil
            self.onInterruption?(engine.isRunning ? .outputLost : .system)
        }
    }

    public func setPlaybackPaused(_ paused: Bool) {
        pauseRequested = paused
        if !paused, output?.hasActivePlayback == true { checkPlaybackRoute() }
        else { output?.setPaused(paused) }
    }

    public func stopPlayback() {
        routeCheck?.cancel()
        routeCheck = nil
        pauseRequested = false
        output?.stop()
    }

    public func stop(resetRoute: Bool = false) {
        reconfiguration?.cancel()
        reconfiguration = nil
        captureHandlers = nil
        mode = nil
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
