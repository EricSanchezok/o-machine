// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation
import o_machine_roamie_ffi

/// Stable operator-facing categories. Do not forward an underlying error, request or path.
enum HostFailure: String, Error {
    case unavailable
    case storage
    case closed
    case staleSession = "stale_session"
    case staleOperation = "stale_operation"
    case cancelled = "operation_cancelled"
    case permissionRequired = "permission_required"
    case pairingRemoved = "pairing_removed"
    case invalidPairingTicket = "invalid_pairing_ticket"
    case invalidAttachment = "invalid_attachment"
    case notificationRelay = "notification_relay"
    case notificationUnsupported = "notification_unsupported"
    case notificationDisableFirst = "notification_disable_first"
    case speechUnavailable = "speech_unavailable"
    case audioFailure = "audio_failure"
    case audioTimeout = "audio_timeout"
    case audioEmpty = "audio_empty"
    case audioTooLong = "audio_too_long"
    case audioLimit = "audio_limit"
    case audioInterrupted = "audio_interrupted"
    case audioOutputLost = "audio_output_lost"

    static func code(for error: Error) -> String {
        if let failure = error as? HostFailure { return failure.rawValue }
        if error is CancellationError { return cancelled.rawValue }
        guard case BridgeError.Failed(let failure) = error else { return unavailable.rawValue }
        return String(describing: failure.code).reduce(into: "") { result, letter in
            if letter.isUppercase { result.append("_") }
            result.append(letter.lowercased())
        }
    }
}
