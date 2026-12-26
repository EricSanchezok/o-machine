// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import o_machine_roamie_ffi

@MainActor
private final class MockBackend: LocationBackend {
    var permission: LocationPermission
    var cachedLocation: LocationSample?
    var requestedAuth = 0
    var startedPrecise: [Bool] = []
    var stoppedCount = 0
    private var onUpdate: (@MainActor ([LocationSample]) -> Void)?
    private var onAuthChange: (@MainActor () -> Void)?
    private var onFailure: (@MainActor (Bool) -> Void)?
    private var authWaiters: [(Int, CheckedContinuation<Void, Never>)] = []
    private var startWaiters: [(Int, CheckedContinuation<Void, Never>)] = []

    init(permission: LocationPermission, cachedLocation: LocationSample? = nil) {
        self.permission = permission
        self.cachedLocation = cachedLocation
    }

    func attach(
        onUpdate: @escaping @MainActor ([LocationSample]) -> Void,
        onAuthChange: @escaping @MainActor () -> Void,
        onFailure: @escaping @MainActor (Bool) -> Void
    ) {
        self.onUpdate = onUpdate
        self.onAuthChange = onAuthChange
        self.onFailure = onFailure
    }

    func requestWhenInUseAuthorization() {
        requestedAuth += 1
        var remaining: [(Int, CheckedContinuation<Void, Never>)] = []
        for (target, continuation) in authWaiters {
            if requestedAuth >= target {
                continuation.resume()
            } else {
                remaining.append((target, continuation))
            }
        }
        authWaiters = remaining
    }

    func startUpdating(precise: Bool) {
        startedPrecise.append(precise)
        var remaining: [(Int, CheckedContinuation<Void, Never>)] = []
        for (target, continuation) in startWaiters {
            if startedPrecise.count >= target {
                continuation.resume()
            } else {
                remaining.append((target, continuation))
            }
        }
        startWaiters = remaining
    }

    func stop() {
        stoppedCount += 1
        onUpdate = nil
        onAuthChange = nil
        onFailure = nil
    }

    func waitForRequestAuth(_ count: Int = 1) async {
        if requestedAuth >= count { return }
        await withCheckedContinuation { continuation in
            authWaiters.append((count, continuation))
        }
    }

    func waitForStartUpdating(_ count: Int = 1) async {
        if startedPrecise.count >= count { return }
        await withCheckedContinuation { continuation in
            startWaiters.append((count, continuation))
        }
    }

    func emitAuth(_ next: LocationPermission) {
        permission = next
        onAuthChange?()
    }

    func emitLocations(_ samples: [LocationSample]) {
        onUpdate?(samples)
    }

    func emitFailure(transient: Bool) {
        onFailure?(transient)
    }
}

@MainActor
private final class MockEnvironment: LocationEnvironment {
    final class Box {
        let handler: @MainActor (LocationAppEvent) -> Void
        init(_ handler: @escaping @MainActor (LocationAppEvent) -> Void) { self.handler = handler }
    }

    private struct PendingSleep {
        let id: UInt64
        let nanoseconds: UInt64
        let continuation: CheckedContinuation<Void, Error>
    }

    var applicationState: ApplicationState = .foreground
    var isProtectedDataAvailable = true
    var globalServicesEnabled = true
    var currentDate = Date(timeIntervalSince1970: 1_700_000_000)
    var currentUptime: TimeInterval = 500.0
    var promptTransitions: [Bool] = []
    private var observers: [Box] = []
    private var observerWaiters: [(Int, CheckedContinuation<Void, Never>)] = []
    private var nextSleepId: UInt64 = 0
    private var pendingSleeps: [PendingSleep] = []
    private var sleepWaiters: [(UInt64, CheckedContinuation<Void, Never>)] = []

    func servicesEnabled() async -> Bool { globalServicesEnabled }
    func now() -> Date { currentDate }
    func uptime() -> TimeInterval { currentUptime }

    func sleep(nanoseconds: UInt64) async throws {
        try Task.checkCancellation()
        nextSleepId += 1
        let id = nextSleepId
        try await withTaskCancellationHandler {
            try await withCheckedThrowingContinuation { (continuation: CheckedContinuation<Void, Error>) in
                if Task.isCancelled {
                    continuation.resume(throwing: CancellationError())
                    return
                }
                pendingSleeps.append(PendingSleep(id: id, nanoseconds: nanoseconds, continuation: continuation))
                var remaining: [(UInt64, CheckedContinuation<Void, Never>)] = []
                for (targetNs, waiter) in sleepWaiters {
                    if targetNs == nanoseconds {
                        waiter.resume()
                    } else {
                        remaining.append((targetNs, waiter))
                    }
                }
                sleepWaiters = remaining
            }
        } onCancel: {
            Task { @MainActor [weak self] in
                self?.cancelSleep(id: id)
            }
        }
    }

    private func cancelSleep(id: UInt64) {
        guard let index = pendingSleeps.firstIndex(where: { $0.id == id }) else { return }
        let entry = pendingSleeps.remove(at: index)
        entry.continuation.resume(throwing: CancellationError())
    }

    func waitForSleep(nanoseconds: UInt64) async {
        if pendingSleeps.contains(where: { $0.nanoseconds == nanoseconds }) { return }
        await withCheckedContinuation { continuation in
            sleepWaiters.append((nanoseconds, continuation))
        }
    }

    func fireSleep(nanoseconds: UInt64) {
        guard let index = pendingSleeps.firstIndex(where: { $0.nanoseconds == nanoseconds }) else {
            fatalError("No pending sleep for \(nanoseconds) ns")
        }
        let entry = pendingSleeps.remove(at: index)
        entry.continuation.resume()
    }

    func observeEvents(_ handler: @escaping @MainActor (LocationAppEvent) -> Void) -> AnyObject {
        let box = Box(handler)
        observers.append(box)
        var remaining: [(Int, CheckedContinuation<Void, Never>)] = []
        for (target, waiter) in observerWaiters {
            if observers.count >= target {
                waiter.resume()
            } else {
                remaining.append((target, waiter))
            }
        }
        observerWaiters = remaining
        return box
    }

    func waitForObservers(_ count: Int) async {
        if observers.count >= count { return }
        await withCheckedContinuation { continuation in
            observerWaiters.append((count, continuation))
        }
    }

    func removeObserver(_ token: AnyObject) {
        guard let box = token as? Box else { return }
        observers.removeAll { $0 === box }
    }

    func setPromptOpen(_ open: Bool) {
        promptTransitions.append(open)
    }

    func post(_ event: LocationAppEvent) {
        switch event {
        case .didBecomeActive: applicationState = .foreground
        case .willResignActive: applicationState = .inactive
        case .didEnterBackground: applicationState = .background
        case .protectedDataUnavailable: isProtectedDataAvailable = false
        }
        for box in observers { box.handler(event) }
    }

    var activeObserverCount: Int { observers.count }
}

@main
@MainActor
struct LocationProbe {
    static func main() async {
        await testPermissionStatusNeverStartsLocation()
        await testGlobalServicesDisabledFailsClosed()
        await testPermissionSheetInactiveAndPreciseFiltering()
        await testPreciseFallbackAfterPrimaryBudget()
        await testInactiveOutsidePromptAndBackgroundDuringPromptCancel()
        await testTaskCancellationCleansUpPromptAndObservers()
        await testCoarseCacheReuseAndStaleFallback()
        await testWaitInteractiveParksAndWakes()
        print("Location observation state transitions passed")
    }

    private static func testPermissionStatusNeverStartsLocation() async {
        for access in [LocationPermission.undetermined, .denied, .approximate, .precise] {
            let backend = MockBackend(permission: access)
            let env = MockEnvironment()
            let reading = await PhoneObservation(.permission, backend: backend, environment: env).read()
            precondition(reading?.permission == access && reading?.fix == nil)
            precondition(backend.requestedAuth == 0 && backend.startedPrecise.isEmpty)
            precondition(env.promptTransitions.isEmpty && env.activeObserverCount == 0)
        }
    }

    private static func testGlobalServicesDisabledFailsClosed() async {
        let backend = MockBackend(permission: .undetermined)
        let env = MockEnvironment()
        env.globalServicesEnabled = false
        let reading = await PhoneObservation(.current, backend: backend, environment: env).read()
        precondition(reading?.permission == .denied)
        precondition(reading?.fix == nil)
        precondition(backend.requestedAuth == 0)
        precondition(backend.startedPrecise.isEmpty)
        precondition(env.promptTransitions.isEmpty)
        precondition(env.activeObserverCount == 0)
    }

    private static func testPermissionSheetInactiveAndPreciseFiltering() async {
        let backend = MockBackend(permission: .undetermined)
        let env = MockEnvironment()
        let observation = PhoneObservation(.current, backend: backend, environment: env)
        let task = Task { await observation.read() }
        await backend.waitForRequestAuth()

        // Permission sheet opens and triggers .willResignActive (.inactive).
        precondition(backend.requestedAuth == 1)
        precondition(env.promptTransitions == [true])
        env.post(.willResignActive)
        precondition(backend.stoppedCount == 0)

        // User grants precise location and app returns to active foreground.
        backend.emitAuth(.precise)
        env.post(.didBecomeActive)
        precondition(env.promptTransitions == [true, false])
        precondition(backend.startedPrecise == [true])

        // Stale pre-start location and coarse 1200m cell fix must not finish yet.
        let started = env.currentDate
        env.currentDate = started.addingTimeInterval(0.5)
        env.currentUptime += 0.5
        backend.emitLocations([
            LocationSample(latitude: 1.0, longitude: 2.0, accuracyM: 10.0,
                           timestamp: started.addingTimeInterval(-1.0), isValidCoordinate: true),
            LocationSample(latitude: 1.0, longitude: 2.0, accuracyM: 1200.0,
                           timestamp: started.addingTimeInterval(0.2), isValidCoordinate: true),
        ])
        precondition(backend.stoppedCount == 0)

        // Accurate GPS fix arrives; wall clock jumped forward 5s but monotonic age stays bounded!
        env.currentDate = started.addingTimeInterval(6.0)
        env.currentUptime += 0.3 // total monotonic elapsed = 0.8s = 800ms
        backend.emitLocations([
            LocationSample(latitude: 31.234567, longitude: 121.491234, accuracyM: 12.0,
                           timestamp: started.addingTimeInterval(0.7), isValidCoordinate: true),
        ])
        let reading = await task.value
        precondition(reading?.permission == .precise)
        precondition(reading?.fix?.latitude == 31.234567)
        precondition(reading?.fix?.accuracyM == 12.0)
        precondition((reading?.fix?.observedAgeMs ?? UInt64.max) <= 800)
        precondition(backend.stoppedCount == 1)
        precondition(env.activeObserverCount == 0)
    }

    private static func testPreciseFallbackAfterPrimaryBudget() async {
        let backend = MockBackend(permission: .precise)
        let env = MockEnvironment()
        let timing = LocationTiming()
        let observation = PhoneObservation(.current, backend: backend, environment: env, timing: timing)
        let task = Task { await observation.read() }
        await backend.waitForStartUpdating()
        await env.waitForSleep(nanoseconds: timing.precisePrimaryBudgetNs)

        let started = env.currentDate
        env.currentDate = started.addingTimeInterval(0.01)
        env.currentUptime += 0.01
        backend.emitLocations([
            LocationSample(latitude: 10.0, longitude: 20.0, accuracyM: 900.0,
                           timestamp: started.addingTimeInterval(0.005), isValidCoordinate: true),
            LocationSample(latitude: 10.1, longitude: 20.1, accuracyM: 250.0,
                           timestamp: started.addingTimeInterval(0.008), isValidCoordinate: true),
        ])
        precondition(backend.stoppedCount == 0)

        // Advance clock while waiting for the primary budget to expire so fallback
        // computes observedAgeMs at delivery time rather than freezing reception time.
        env.currentDate = started.addingTimeInterval(8.0)
        env.currentUptime += 7.99
        env.fireSleep(nanoseconds: timing.precisePrimaryBudgetNs)
        let reading = await task.value
        precondition(reading?.permission == .precise)
        precondition(reading?.fix?.accuracyM == 250.0)
        precondition(reading?.fix?.observedAgeMs == 7_992)
        precondition(backend.stoppedCount == 1)
        precondition(env.activeObserverCount == 0)
    }

    private static func testInactiveOutsidePromptAndBackgroundDuringPromptCancel() async {
        // 1. .willResignActive during live sensor read (not prompting) cancels immediately.
        let backend1 = MockBackend(permission: .precise)
        let env1 = MockEnvironment()
        let task1 = Task { await PhoneObservation(.current, backend: backend1, environment: env1).read() }
        await backend1.waitForStartUpdating()
        env1.post(.willResignActive)
        let reading1 = await task1.value
        precondition(reading1 == nil)
        precondition(backend1.stoppedCount == 1)
        precondition(env1.activeObserverCount == 0)

        // 2. .didEnterBackground during an active permission sheet cancels and clears prompt state.
        let backend2 = MockBackend(permission: .undetermined)
        let env2 = MockEnvironment()
        let task2 = Task { await PhoneObservation(.current, backend: backend2, environment: env2).read() }
        await backend2.waitForRequestAuth()
        precondition(env2.promptTransitions == [true])
        env2.post(.didEnterBackground)
        let reading2 = await task2.value
        precondition(reading2 == nil)
        precondition(env2.promptTransitions == [true, false])
        precondition(backend2.stoppedCount == 1)
        precondition(env2.activeObserverCount == 0)
    }

    private static func testTaskCancellationCleansUpPromptAndObservers() async {
        let backend = MockBackend(permission: .undetermined)
        let env = MockEnvironment()
        let task = Task { await PhoneObservation(.current, backend: backend, environment: env).read() }
        await backend.waitForRequestAuth()
        precondition(env.promptTransitions == [true])
        task.cancel()
        let cancelled = await task.value
        precondition(cancelled == nil)
        precondition(env.promptTransitions == [true, false])
        precondition(backend.stoppedCount == 1)
        precondition(env.activeObserverCount == 0)
    }

    private static func testCoarseCacheReuseAndStaleFallback() async {
        let env = MockEnvironment()
        // Fresh 30s cached location is reused immediately without starting updates.
        let fresh = LocationSample(
            latitude: 37.77, longitude: -122.42, accuracyM: 500.0,
            timestamp: env.currentDate.addingTimeInterval(-30.0), isValidCoordinate: true
        )
        let cachedBackend = MockBackend(permission: .precise, cachedLocation: fresh)
        let cachedReading = await PhoneObservation(.coarse, backend: cachedBackend, environment: env).read()
        precondition(cachedReading?.permission == .precise)
        precondition(cachedReading?.fix?.observedAgeMs == 30_000)
        precondition(cachedBackend.startedPrecise.isEmpty)

        // Stale 180s cached location is ignored and starts low-power updates.
        let stale = LocationSample(
            latitude: 37.77, longitude: -122.42, accuracyM: 500.0,
            timestamp: env.currentDate.addingTimeInterval(-180.0), isValidCoordinate: true
        )
        let liveBackend = MockBackend(permission: .approximate, cachedLocation: stale)
        let task = Task { await PhoneObservation(.coarse, backend: liveBackend, environment: env).read() }
        await liveBackend.waitForStartUpdating()
        precondition(liveBackend.startedPrecise == [false])
        liveBackend.emitLocations([
            LocationSample(latitude: 37.78, longitude: -122.41, accuracyM: 1000.0,
                           timestamp: env.currentDate.addingTimeInterval(-45.0), isValidCoordinate: true),
        ])
        let liveReading = await task.value
        precondition(liveReading?.permission == .approximate)
        precondition(liveReading?.fix?.observedAgeMs == 45_000)
        precondition(env.activeObserverCount == 0)
    }

    private static func testWaitInteractiveParksAndWakes() async {
        let env = MockEnvironment()
        env.applicationState = .inactive
        let wakeTask = Task { await waitInteractiveLocation(environment: env) }
        await env.waitForObservers(1)
        precondition(env.activeObserverCount == 1)
        env.post(.didBecomeActive)
        let woke = await wakeTask.value
        precondition(woke == true)
        precondition(env.activeObserverCount == 0)

        env.applicationState = .inactive
        let bgTask = Task { await waitInteractiveLocation(environment: env) }
        await env.waitForObservers(1)
        env.post(.didEnterBackground)
        let backgrounded = await bgTask.value
        precondition(backgrounded == false)
        precondition(env.activeObserverCount == 0)
    }
}
