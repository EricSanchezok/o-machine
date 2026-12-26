// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import o_machine_roamie_ffi

struct LocationSample: Sendable {
    let latitude: Double
    let longitude: Double
    let accuracyM: Double
    let timestamp: Date
    let isValidCoordinate: Bool
}

enum LocationAppEvent: Sendable {
    case didBecomeActive
    case willResignActive
    case didEnterBackground
    case protectedDataUnavailable
}

struct LocationTiming: Sendable {
    var preciseAcceptAccuracyM: Double = 100.0
    var precisePrimaryBudgetNs: UInt64 = 8_000_000_000
    var currentTimeoutNs: UInt64 = 12_000_000_000
    var coarseTimeoutNs: UInt64 = 2_000_000_000
    var coarseMaxAgeSeconds: TimeInterval = 120.0
    var futureClockSlackSeconds: TimeInterval = 5.0
}

@MainActor
protocol LocationBackend: AnyObject {
    var permission: LocationPermission { get }
    var cachedLocation: LocationSample? { get }
    func attach(
        onUpdate: @escaping @MainActor ([LocationSample]) -> Void,
        onAuthChange: @escaping @MainActor () -> Void,
        onFailure: @escaping @MainActor (Bool) -> Void
    )
    func requestWhenInUseAuthorization()
    func startUpdating(precise: Bool)
    func stop()
}

@MainActor
protocol LocationEnvironment: AnyObject {
    var applicationState: ApplicationState { get }
    var isProtectedDataAvailable: Bool { get }
    func servicesEnabled() async -> Bool
    func now() -> Date
    func uptime() -> TimeInterval
    func sleep(nanoseconds: UInt64) async throws
    func observeEvents(_ handler: @escaping @MainActor (LocationAppEvent) -> Void) -> AnyObject
    func removeObserver(_ token: AnyObject)
    func setPromptOpen(_ open: Bool)
}

@MainActor
func waitInteractiveLocation(environment: any LocationEnvironment) async -> Bool {
    if environment.applicationState == .foreground && environment.isProtectedDataAvailable {
        return true
    }
    if environment.applicationState == .background {
        return false
    }
    final class WaitState {
        var continuation: CheckedContinuation<Bool, Never>?
        var observer: AnyObject?
    }
    let state = WaitState()
    let finish: @MainActor (Bool) -> Void = { ready in
        guard let continuation = state.continuation else { return }
        state.continuation = nil
        if let observer = state.observer {
            state.observer = nil
            environment.removeObserver(observer)
        }
        continuation.resume(returning: ready)
    }
    return await withTaskCancellationHandler {
        await withCheckedContinuation { continuation in
            guard !Task.isCancelled else {
                return continuation.resume(returning: false)
            }
            if environment.applicationState == .foreground && environment.isProtectedDataAvailable {
                return continuation.resume(returning: true)
            }
            if environment.applicationState == .background {
                return continuation.resume(returning: false)
            }
            state.continuation = continuation
            state.observer = environment.observeEvents { event in
                switch event {
                case .didBecomeActive:
                    if environment.isProtectedDataAvailable {
                        finish(true)
                    }
                case .didEnterBackground, .protectedDataUnavailable:
                    finish(false)
                case .willResignActive:
                    break
                }
            }
        }
    } onCancel: {
        Task { @MainActor in finish(false) }
    }
}

/// Each operation owns its backend callbacks and timers, so a callback from a
/// cancelled request can never satisfy a later one on another pairing.
@MainActor
final class PhoneObservation {
    private let purpose: LocationPurpose
    private let backend: any LocationBackend
    private let environment: any LocationEnvironment
    private let timing: LocationTiming
    private var pending: CheckedContinuation<LocationReading?, Never>?
    private var observer: AnyObject?
    private var convergenceTask: Task<Void, Never>?
    private var timeoutTask: Task<Void, Never>?
    private var asking = false
    private var started: Date?
    private var startedUptime: TimeInterval = 0
    private var preferHighAccuracy = false
    private var fallbackAllowed = false
    private var bestFallback: LocationSample?

    init(
        _ purpose: LocationPurpose,
        backend: any LocationBackend,
        environment: any LocationEnvironment,
        timing: LocationTiming = LocationTiming()
    ) {
        self.purpose = purpose
        self.backend = backend
        self.environment = environment
        self.timing = timing
    }

    func read() async -> LocationReading? {
        guard !Task.isCancelled,
              environment.applicationState == .foreground,
              environment.isProtectedDataAvailable else {
            return nil
        }
        let enabled = await environment.servicesEnabled()
        guard !Task.isCancelled,
              environment.applicationState == .foreground,
              environment.isProtectedDataAvailable else {
            return nil
        }
        guard enabled else {
            return LocationReading(permission: .denied, fix: nil)
        }
        return await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                guard !Task.isCancelled else { return continuation.resume(returning: nil) }
                pending = continuation
                observer = environment.observeEvents { [weak self] event in
                    self?.handleEvent(event)
                }
                backend.attach(
                    onUpdate: { [weak self] locations in self?.handleLocations(locations) },
                    onAuthChange: { [weak self] in self?.advance() },
                    onFailure: { [weak self] transient in self?.handleFailure(transient: transient) }
                )
                advance()
            }
        } onCancel: {
            Task { @MainActor in self.cancel() }
        }
    }

    private func handleEvent(_ event: LocationAppEvent) {
        switch event {
        case .didBecomeActive:
            advance()
        case .willResignActive:
            if !asking { cancel() }
        case .didEnterBackground, .protectedDataUnavailable:
            cancel()
        }
    }

    private func cancel() { finish(nil) }

    private func setAsking(_ next: Bool) {
        guard asking != next else { return }
        asking = next
        environment.setPromptOpen(next)
    }

    private func finish(_ reading: LocationReading?) {
        guard let continuation = pending else { return }
        pending = nil
        convergenceTask?.cancel()
        convergenceTask = nil
        timeoutTask?.cancel()
        timeoutTask = nil
        setAsking(false)
        if let observer {
            self.observer = nil
            environment.removeObserver(observer)
        }
        backend.stop()
        continuation.resume(returning: reading)
    }

    private func advance() {
        guard pending != nil, environment.applicationState == .foreground else { return }
        guard environment.isProtectedDataAvailable else { return cancel() }
        let access = backend.permission
        if access == .undetermined && purpose == .current {
            if !asking {
                setAsking(true)
                backend.requestWhenInUseAuthorization()
            }
            return
        }
        setAsking(false)
        guard purpose != .permission, access == .precise || access == .approximate else {
            return finish(LocationReading(permission: access, fix: nil))
        }
        guard started == nil else { return }
        let now = environment.now()
        if purpose == .coarse, let cached = backend.cachedLocation,
           let fix = makeCoarseFix(cached, now: now) {
            return finish(LocationReading(permission: access, fix: fix))
        }
        started = now
        startedUptime = environment.uptime()
        let precise = purpose == .current && access == .precise
        preferHighAccuracy = precise
        fallbackAllowed = !precise
        let env = environment
        if precise {
            let budgetNs = timing.precisePrimaryBudgetNs
            convergenceTask = Task { @MainActor [weak self] in
                try? await env.sleep(nanoseconds: budgetNs)
                guard !Task.isCancelled else { return }
                self?.allowFallback()
            }
        }
        let timeoutNs = purpose == .current ? timing.currentTimeoutNs : timing.coarseTimeoutNs
        timeoutTask = Task { @MainActor [weak self] in
            try? await env.sleep(nanoseconds: timeoutNs)
            guard !Task.isCancelled else { return }
            self?.finishOnTimeout()
        }
        backend.startUpdating(precise: precise)
    }

    private func allowFallback() {
        guard pending != nil, let started else { return }
        fallbackAllowed = true
        if let best = bestFallback {
            let access = backend.permission
            guard access == .precise || access == .approximate else { return cancel() }
            guard let fix = makeCurrentFix(best, started: started, now: environment.now()) else { return }
            finish(LocationReading(permission: access, fix: fix))
        }
    }

    private func finishOnTimeout() {
        guard pending != nil else { return }
        guard environment.applicationState == .foreground,
              environment.isProtectedDataAvailable else {
            return cancel()
        }
        let access = backend.permission
        let fix: LocationFix?
        if access == .precise || access == .approximate,
           let best = bestFallback,
           let started {
            fix = makeCurrentFix(best, started: started, now: environment.now())
        } else {
            fix = nil
        }
        finish(LocationReading(permission: access, fix: fix))
    }

    private func makeCoarseFix(_ sample: LocationSample, now: Date) -> LocationFix? {
        guard sample.isValidCoordinate, sample.accuracyM >= 0 else { return nil }
        if sample.timestamp.timeIntervalSince(now) > timing.futureClockSlackSeconds { return nil }
        let age = max(0.0, now.timeIntervalSince(sample.timestamp))
        guard age <= timing.coarseMaxAgeSeconds else { return nil }
        return LocationFix(
            latitude: sample.latitude,
            longitude: sample.longitude,
            accuracyM: sample.accuracyM,
            observedAgeMs: UInt64((age * 1000.0).rounded())
        )
    }

    private func makeCurrentFix(_ sample: LocationSample, started: Date, now: Date) -> LocationFix? {
        guard sample.isValidCoordinate, sample.accuracyM >= 0 else { return nil }
        guard sample.timestamp >= started else { return nil }
        if sample.timestamp.timeIntervalSince(now) > timing.futureClockSlackSeconds { return nil }
        let wallAge = max(0.0, now.timeIntervalSince(sample.timestamp))
        let monotonicElapsed = max(0.0, environment.uptime() - startedUptime)
        let boundedAge = min(wallAge, monotonicElapsed)
        return LocationFix(
            latitude: sample.latitude,
            longitude: sample.longitude,
            accuracyM: sample.accuracyM,
            observedAgeMs: UInt64((boundedAge * 1000.0).rounded())
        )
    }

    private func handleLocations(_ locations: [LocationSample]) {
        guard pending != nil, let started else { return }
        guard environment.applicationState == .foreground,
              environment.isProtectedDataAvailable else {
            return cancel()
        }
        let access = backend.permission
        guard access == .precise || access == .approximate else { return cancel() }
        let now = environment.now()
        for sample in locations {
            let candidate = purpose == .current
                ? makeCurrentFix(sample, started: started, now: now)
                : makeCoarseFix(sample, now: now)
            guard let fix = candidate else { continue }
            if !preferHighAccuracy || fallbackAllowed || fix.accuracyM <= timing.preciseAcceptAccuracyM {
                finish(LocationReading(permission: access, fix: fix))
                return
            }
            if bestFallback == nil || sample.accuracyM < bestFallback!.accuracyM {
                bestFallback = sample
            }
        }
    }

    private func handleFailure(transient: Bool) {
        if transient { return }
        finish(LocationReading(permission: backend.permission, fix: nil))
    }
}

#if canImport(UIKit)
import CoreLocation
import UIKit

@MainActor
private final class CoreLocationBackend: NSObject, @preconcurrency CLLocationManagerDelegate, LocationBackend {
    private let manager = CLLocationManager()
    private var onUpdate: (@MainActor ([LocationSample]) -> Void)?
    private var onAuthChange: (@MainActor () -> Void)?
    private var onFailure: (@MainActor (Bool) -> Void)?

    var permission: LocationPermission {
        switch manager.authorizationStatus {
        case .notDetermined: return .undetermined
        case .authorizedAlways, .authorizedWhenInUse:
            return manager.accuracyAuthorization == .fullAccuracy ? .precise : .approximate
        default: return .denied
        }
    }

    var cachedLocation: LocationSample? {
        manager.location.map(Self.sample)
    }

    func attach(
        onUpdate: @escaping @MainActor ([LocationSample]) -> Void,
        onAuthChange: @escaping @MainActor () -> Void,
        onFailure: @escaping @MainActor (Bool) -> Void
    ) {
        self.onUpdate = onUpdate
        self.onAuthChange = onAuthChange
        self.onFailure = onFailure
        manager.delegate = self
    }

    func requestWhenInUseAuthorization() {
        manager.requestWhenInUseAuthorization()
    }

    func startUpdating(precise: Bool) {
        manager.desiredAccuracy = precise ? kCLLocationAccuracyBest : kCLLocationAccuracyKilometer
        manager.startUpdatingLocation()
    }

    func stop() {
        manager.delegate = nil
        manager.stopUpdatingLocation()
        onUpdate = nil
        onAuthChange = nil
        onFailure = nil
    }

    func locationManagerDidChangeAuthorization(_ manager: CLLocationManager) {
        onAuthChange?()
    }

    func locationManager(_ manager: CLLocationManager, didUpdateLocations locations: [CLLocation]) {
        onUpdate?(locations.map(Self.sample))
    }

    func locationManager(_ manager: CLLocationManager, didFailWithError error: Error) {
        onFailure?((error as? CLError)?.code == .locationUnknown)
    }

    private static func sample(_ location: CLLocation) -> LocationSample {
        LocationSample(
            latitude: location.coordinate.latitude,
            longitude: location.coordinate.longitude,
            accuracyM: location.horizontalAccuracy,
            timestamp: location.timestamp,
            isValidCoordinate: CLLocationCoordinate2DIsValid(location.coordinate)
        )
    }
}

@MainActor
private final class UIKitLocationEnvironment: LocationEnvironment {
    private let onPromptStateChanged: (@MainActor (Bool) -> Void)?

    init(onPromptStateChanged: (@MainActor (Bool) -> Void)?) {
        self.onPromptStateChanged = onPromptStateChanged
    }

    var applicationState: ApplicationState { DeviceLifecycle.application }
    var isProtectedDataAvailable: Bool { UIApplication.shared.isProtectedDataAvailable }

    func servicesEnabled() async -> Bool {
        await withCheckedContinuation { continuation in
            DispatchQueue.global(qos: .userInitiated).async {
                continuation.resume(returning: CLLocationManager.locationServicesEnabled())
            }
        }
    }

    func now() -> Date { Date() }
    func uptime() -> TimeInterval { ProcessInfo.processInfo.systemUptime }
    func sleep(nanoseconds: UInt64) async throws {
        try await Task.sleep(nanoseconds: nanoseconds)
    }

    func observeEvents(_ handler: @escaping @MainActor (LocationAppEvent) -> Void) -> AnyObject {
        let center = NotificationCenter.default
        let pairs: [(Notification.Name, LocationAppEvent)] = [
            (UIApplication.didBecomeActiveNotification, .didBecomeActive),
            (UIApplication.willResignActiveNotification, .willResignActive),
            (UIApplication.didEnterBackgroundNotification, .didEnterBackground),
            (UIApplication.protectedDataWillBecomeUnavailableNotification, .protectedDataUnavailable),
        ]
        let tokens = pairs.map { name, event in
            center.addObserver(forName: name, object: nil, queue: .main) { _ in
                MainActor.assumeIsolated { handler(event) }
            }
        }
        return ObserverBox(tokens)
    }

    func removeObserver(_ token: AnyObject) {
        let center = NotificationCenter.default
        if let box = token as? ObserverBox {
            for item in box.tokens { center.removeObserver(item) }
        }
    }

    func setPromptOpen(_ open: Bool) {
        onPromptStateChanged?(open)
    }
}

private final class ObserverBox {
    let tokens: [NSObjectProtocol]
    init(_ tokens: [NSObjectProtocol]) { self.tokens = tokens }
}

@MainActor
final class PhoneLocation: LocationSensor {
    // Reading system authorization must never start a sensor, a watch or a permission request.
    static func permissionStatus() -> String {
        switch CoreLocationBackend().permission {
        case .undetermined: return "undetermined"
        case .denied: return "denied"
        case .approximate: return "approximate"
        case .precise: return "precise"
        }
    }

    var onPromptStateChanged: (@MainActor (Bool) -> Void)?

    func waitInteractive() async -> Bool {
        let env = UIKitLocationEnvironment(onPromptStateChanged: onPromptStateChanged)
        return await waitInteractiveLocation(environment: env)
    }

    func observe(purpose: LocationPurpose) async -> LocationReading? {
        let env = UIKitLocationEnvironment(onPromptStateChanged: onPromptStateChanged)
        return await PhoneObservation(purpose, backend: CoreLocationBackend(), environment: env).read()
    }
}
#endif
