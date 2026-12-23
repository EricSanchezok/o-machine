// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import o_machine_roamie_ffi

enum NotificationPermission: String {
    case granted, undetermined, blocked
}

@MainActor
struct NotificationDirectory {
    private var value: [String: Any]

    private static func object(_ text: String) throws -> [String: Any] {
        guard let object = try JSONSerialization.jsonObject(with: Data(text.utf8)) as? [String: Any] else {
            throw HostFailure.unavailable
        }
        return object
    }

    static func loadLive(session: SessionHandle, origins: [String]) async throws -> Self {
        let directory = try await session.notificationDirectory(trustedOrigins: origins)
        return Self(value: try object(directory))
    }

    static func load(session: SessionHandle, origins: [String]) async throws -> Self {
        do {
            return try await loadLive(session: session, origins: origins)
        } catch {
            try Task.checkCancellation()
            let snapshot = try await session.notificationSettings()
            return Self(value: ["device": try object(snapshot), "instances": [], "offline": true])
        }
    }

    func validateEnrollmentTarget(_ namespace: String) throws {
        let device = value["device"] as? [String: Any]
        if device?["registration"] as? String == "service_changed" {
            throw HostFailure.notificationDisableFirst
        }
        let instances = value["instances"] as? [[String: Any]] ?? []
        let trusted = instances.contains {
            ($0["namespace"] as? String) == namespace && $0["trusted_origin"] is String
        }
        guard trusted else { throw HostFailure.notificationRelay }
    }

    func display(choice: NotificationChoice?, permission: NotificationPermission, supported: Bool,
                 initialGrant: Bool = false, reminderAt: Double = 0) throws -> String {
        var result = value
        result["permission"] = permission.rawValue
        result["initialGrant"] = initialGrant
        result["reminderAt"] = reminderAt
        result["automatic"] = supported ? ["apns"] : []
        result["distributors"] = [String]()
        if let choice {
            let phase = choice.displayedPhase(now: Date())
            result["transport"] = phase.rawValue
            if phase == .requesting { result["addressDeadline"] = choice.addressDeadline.timeIntervalSince1970 * 1000 }
            result["selectedNamespace"] = choice.namespace
            result["selectedProvider"] = "apns"
        }
        return String(decoding: try JSONSerialization.data(withJSONObject: result), as: UTF8.self)
    }
}
