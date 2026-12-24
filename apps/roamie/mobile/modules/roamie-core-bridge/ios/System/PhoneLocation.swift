// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import CoreLocation
import UIKit
import o_machine_roamie_ffi

/// Each operation owns its delegate, so a callback from a cancelled request
/// can never satisfy a later one on another pairing.
@MainActor
final class PhoneLocation: LocationSensor {
    func observe(purpose: LocationPurpose) async -> LocationReading? {
        guard DeviceLifecycle.application == .foreground, UIApplication.shared.isProtectedDataAvailable else {
            return nil
        }
        return await PhoneObservation(purpose).read()
    }
}

@MainActor
private final class PhoneObservation: NSObject, @preconcurrency CLLocationManagerDelegate {
    private let manager = CLLocationManager()
    private let purpose: LocationPurpose
    private var pending: CheckedContinuation<LocationReading?, Never>?
    private var asking = false
    private var started: Date?

    init(_ purpose: LocationPurpose) {
        self.purpose = purpose
    }

    private var permission: LocationPermission {
        switch manager.authorizationStatus {
        case .notDetermined: return .undetermined
        case .authorizedAlways, .authorizedWhenInUse:
            return manager.accuracyAuthorization == .fullAccuracy ? .precise : .approximate
        default: return .denied
        }
    }

    func read() async -> LocationReading? {
        await withTaskCancellationHandler {
            await withCheckedContinuation { continuation in
                guard !Task.isCancelled else { return continuation.resume(returning: nil) }
                pending = continuation
                let center = NotificationCenter.default
                for event in [UIApplication.didEnterBackgroundNotification,
                              UIApplication.protectedDataWillBecomeUnavailableNotification] {
                    center.addObserver(self, selector: #selector(cancel), name: event, object: nil)
                }
                center.addObserver(self, selector: #selector(interrupt),
                                   name: UIApplication.willResignActiveNotification, object: nil)
                center.addObserver(self, selector: #selector(advance),
                                   name: UIApplication.didBecomeActiveNotification, object: nil)
                manager.delegate = self
                advance()
            }
        } onCancel: {
            Task { @MainActor in self.cancel() }
        }
    }

    @objc private func interrupt() {
        if !asking { cancel() }
    }

    @objc private func cancel() { finish(nil) }

    private func finish(_ reading: LocationReading?) {
        guard let continuation = pending else { return }
        pending = nil
        NotificationCenter.default.removeObserver(self)
        manager.delegate = nil
        manager.stopUpdatingLocation()
        continuation.resume(returning: reading)
    }

    @objc private func advance() {
        guard pending != nil, DeviceLifecycle.application == .foreground else { return }
        guard UIApplication.shared.isProtectedDataAvailable else { return cancel() }
        let access = permission
        if access == .undetermined && purpose == .current {
            if !asking {
                asking = true
                manager.requestWhenInUseAuthorization()
            }
            return
        }
        asking = false
        guard purpose != .permission, access == .precise || access == .approximate else {
            return finish(LocationReading(permission: access, fix: nil))
        }
        guard started == nil else { return }
        started = Date()
        manager.desiredAccuracy = purpose == .current && access == .precise
            ? kCLLocationAccuracyBest : kCLLocationAccuracyKilometer
        manager.startUpdatingLocation()
    }

    func locationManagerDidChangeAuthorization(_ manager: CLLocationManager) { advance() }

    func locationManager(_ manager: CLLocationManager, didUpdateLocations locations: [CLLocation]) {
        guard let started, let location = locations.last,
              location.horizontalAccuracy >= 0, CLLocationCoordinate2DIsValid(location.coordinate),
              location.timestamp >= started.addingTimeInterval(purpose == .current ? 0 : -120) else { return }
        guard DeviceLifecycle.application == .foreground, UIApplication.shared.isProtectedDataAvailable else {
            return cancel()
        }
        let access = permission
        guard access == .precise || access == .approximate else { return cancel() }
        let fix = LocationFix(latitude: location.coordinate.latitude, longitude: location.coordinate.longitude,
                              accuracyM: location.horizontalAccuracy,
                              observedAtMs: Int64(location.timestamp.timeIntervalSince1970 * 1000))
        finish(LocationReading(permission: access, fix: fix))
    }

    func locationManager(_ manager: CLLocationManager, didFailWithError error: Error) {
        if (error as? CLError)?.code == .locationUnknown { return }
        finish(LocationReading(permission: permission, fix: nil))
    }
}
