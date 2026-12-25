// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import o_machine_roamie_ffi

/// Owns a single UniFFI worker and cursor. Rust owns durable selection and recovery.
/// All mutable host state is confined to MainActor. The async FFI runs on Tokio.
@MainActor
final class RuntimeHost {
    private var worker: RoamieRuntimeHandle?
    private var subscription: StatusSubscription?
    private let location: LocationSensor?
    private var locationTask: Task<Void, Never>?
    private var observation: Task<Void, Never>?
    private var startup: Task<Void, Error>?
    private var pendingHostUpdate: Task<Void, Error>?
    private var closed = false
    private var selecting = false
    private var lastConnected: String?
    private(set) var state: HostState
    var onChange: (() -> Void)?
    var onConnected: (() -> Void)?
    var onStatus: ((RuntimeStatus) -> Void)?

    init(state: HostState, location: LocationSensor? = nil) {
        self.location = location
        self.state = state
    }

    func initialize(directories: StorageDirectories, vault: SecretVaultBridge, audio: AudioSink) async throws {
        guard !closed else { throw HostFailure.closed }
        if let startup { return try await startup.value }
        guard worker == nil else { return }
        let task = Task {
            let initial = state
            let runtime = try await RoamieRuntimeHandle.open(
                directories: directories, vault: NativeSecretVault(bridge: vault),
                host: initial, config: defaultRuntimeConfig(), audio: audio
            )
            guard !closed else {
                try await runtime.shutdown()
                throw HostFailure.closed
            }
            worker = runtime
            if state != initial { try await submitHostState(runtime) }
            // Every suspension above can let shutdown retire the worker. Do
            // not install an observer or activate a pairing after that point.
            guard !closed else { throw HostFailure.closed }
            observe(runtime.subscribe())
            if let location {
                locationTask = Task { try? await runtime.serveLocation(platform: .ios, sensor: location) }
            }
            if let pairing = try await runtime.launchPairing() {
                guard !closed else { throw HostFailure.closed }
                do { _ = try await runtime.activate(pairing: pairing) }
                catch { if !closed { onChange?() } }
            }
            guard !closed else { throw HostFailure.closed }
        }
        startup = task
        defer { startup = nil }
        do { try await task.value }
        catch {
            let tasks = detachObservers()
            if let runtime = worker {
                worker = nil
                try? await runtime.shutdown()
            }
            await tasks.finish()
            throw error
        }
    }

    func current() throws -> RoamieRuntimeHandle {
        guard let worker, !closed else { throw HostFailure.closed }
        return worker
    }

    func session(_ generation: String) throws -> SessionHandle {
        guard let session = try current().currentSession(), session.id().generation == generation else {
            throw HostFailure.staleSession
        }
        return session
    }

    func withSession<T>(_ generation: String, _ action: (SessionHandle) async throws -> T) async throws -> T {
        let selected = try session(generation)
        let result = try await action(selected)
        guard try current().status().version?.sessionId == selected.id() else { throw HostFailure.staleSession }
        return result
    }

    func redeem(_ uri: String) async throws {
        guard !selecting else { throw HostFailure.staleOperation }
        selecting = true
        defer { selecting = false }
        let runtime = try current()
        let pairing = try await runtime.pair(uri: uri, platform: .ios, deviceLabel: nil)
        _ = try await runtime.activate(pairing: pairing)
        onChange?()
    }

    func withPairing(_ instance: String,
                     _ action: (RoamieRuntimeHandle, PairingHandle) async throws -> Void) async throws {
        guard !selecting else { throw HostFailure.staleOperation }
        selecting = true
        defer { selecting = false }
        let runtime = try current()
        guard let pairing = try await runtime.pairings().first(where: { $0.instanceId() == instance }) else {
            throw HostFailure.pairingRemoved
        }
        try await action(runtime, pairing)
        onChange?()
    }

    func update(_ change: (inout HostState) -> Void) async throws {
        guard !closed else { throw HostFailure.closed }
        let previous = state
        change(&state)
        guard let worker, previous != state else { return }
        try await submitHostState(worker)
    }

    /// Serialize snapshots in arrival order, including changes during startup.
    /// MainActor alone permits a second update while the first FFI call awaits.
    private func submitHostState(_ runtime: RoamieRuntimeHandle) async throws {
        let previous = pendingHostUpdate
        let snapshot = state
        let task = Task {
            _ = await previous?.result
            guard !closed, worker === runtime else { throw HostFailure.closed }
            try await runtime.updateHost(host: snapshot)
        }
        pendingHostUpdate = task
        defer { if pendingHostUpdate == task { pendingHostUpdate = nil } }
        try await task.value
    }

    private func observe(_ cursor: StatusSubscription) {
        subscription = cursor
        observation = Task { [weak self] in
            do {
                var status = try await cursor.latest()
                while !Task.isCancelled {
                    self?.receive(status)
                    status = try await cursor.changed()
                }
            } catch {
                if !Task.isCancelled { self?.onChange?() }
            }
        }
    }

    private func receive(_ status: RuntimeStatus) {
        let previous = lastConnected
        let environment = status.environment
        let connected = environment?.application == .foreground &&
            environment?.authentication == .authenticated && environment?.data == .connected
        lastConnected = connected ? status.version?.sessionId.generation : nil
        if lastConnected != nil && lastConnected != previous { onConnected?() }
        onStatus?(status)
        onChange?()
    }

    private struct DetachedObservers {
        let location: Task<Void, Never>?
        let observation: Task<Void, Never>?

        func finish() async {
            await location?.value
            await observation?.value
        }
    }

    private func detachObservers() -> DetachedObservers {
        let location = locationTask
        locationTask = nil
        location?.cancel()
        let currentObservation = observation
        observation = nil
        currentObservation?.cancel()
        subscription?.cancel()
        subscription = nil
        lastConnected = nil
        return DetachedObservers(location: location, observation: currentObservation)
    }

    func shutdown() async {
        guard !closed else { return }
        closed = true
        startup?.cancel()
        let tasks = detachObservers()
        let runtime = worker
        worker = nil
        _ = await pendingHostUpdate?.result
        try? await runtime?.shutdown()
        await tasks.finish()
        _ = await startup?.result
    }
}
