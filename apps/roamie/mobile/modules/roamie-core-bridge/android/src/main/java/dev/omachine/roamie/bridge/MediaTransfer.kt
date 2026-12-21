// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.ensureActive
import uniffi.o_machine_roamie_ffi.MediaCancellation

// UniFFI may keep polling a transfer when its host coroutine is gone. The
// caller cancels Rust immediately and keeps the handle until the child exits.
internal suspend fun <T> withMediaCancellation(operation: suspend (MediaCancellation) -> T): T =
    MediaCancellation().use { token ->
        coroutineScope {
            ensureActive()
            val pending = async(start = CoroutineStart.UNDISPATCHED) { operation(token) }
            try {
                pending.await()
            } catch (cancelled: CancellationException) {
                token.cancel()
                throw cancelled
            }
        }
    }
