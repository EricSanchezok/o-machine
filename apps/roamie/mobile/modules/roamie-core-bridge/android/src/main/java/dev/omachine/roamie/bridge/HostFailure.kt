// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import expo.modules.kotlin.exception.CodedException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.o_machine_roamie_ffi.BridgeException
import uniffi.o_machine_roamie_ffi.FailureCode

/** Stable operator-facing categories matching Swift `HostFailure`. */
internal enum class HostFailureCode(val wire: String) {
    UNAVAILABLE("unavailable"),
    STORAGE("storage"),
    CLOSED("closed"),
    STALE_SESSION("stale_session"),
    STALE_OPERATION("stale_operation"),
    CANCELLED("operation_cancelled"),
    PERMISSION_REQUIRED("permission_required"),
    PAIRING_REMOVED("pairing_removed"),
    INVALID_PAIRING_TICKET("invalid_pairing_ticket"),
    INVALID_ATTACHMENT("invalid_attachment"),
    MEDIA_TOO_LARGE("media_too_large"),
    AT_CAPACITY("at_capacity"),
    NOTIFICATION_RELAY("notification_relay"),
    NOTIFICATION_UNSUPPORTED("notification_unsupported"),
    NOTIFICATION_DISABLE_FIRST("notification_disable_first"),
    SPEECH_UNAVAILABLE("speech_unavailable"),
    AUDIO_FAILURE("audio_failure"),
    AUDIO_EMPTY("audio_empty"),
    AUDIO_TOO_LONG("audio_too_long"),
    AUDIO_INTERRUPTED("audio_interrupted"),
    AUDIO_OUTPUT_LOST("audio_output_lost"),
}

/** No provider response, intent, server address or file path can escape the bridge. */
internal class HostFailure private constructor(code: String) :
    CodedException(code, "Roamie operation unavailable", null) {
    constructor(failure: HostFailureCode) : this(failure.wire)

    companion object {
        fun fromBridge(code: FailureCode): HostFailure = HostFailure(code.name.lowercase())
    }
}

internal suspend fun <T> deviceOperation(work: suspend () -> T): T = withContext(Dispatchers.IO) {
    try { work() }
    catch (cancelled: CancellationException) { throw cancelled }
    catch (failure: HostFailure) { throw failure }
    catch (failure: BridgeException.Failed) { throw HostFailure.fromBridge(failure.failure.code) }
    catch (_: SecurityException) { throw HostFailure(HostFailureCode.PERMISSION_REQUIRED) }
    catch (_: Exception) { throw HostFailure(HostFailureCode.UNAVAILABLE) }
}
