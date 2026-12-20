// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import expo.modules.kotlin.exception.CodedException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import uniffi.o_machine_roamie_ffi.BridgeException

/** No provider response, intent, server address or file path can escape the bridge. */
internal class HostFailure(code: String) : CodedException(code, "Roamie operation unavailable", null)

internal suspend fun <T> deviceOperation(work: suspend () -> T): T = withContext(Dispatchers.IO) {
    try { work() }
    catch (cancelled: CancellationException) { throw cancelled }
    catch (failure: HostFailure) { throw failure }
    catch (failure: BridgeException.Failed) { throw HostFailure(failure.failure.code.name.lowercase()) }
    catch (_: SecurityException) { throw HostFailure("permission_required") }
    catch (_: Exception) { throw HostFailure("unavailable") }
}
