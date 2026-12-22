// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFalse
import kotlin.test.assertNull
import kotlin.test.assertTrue

class RuntimeLeaseTest {
    @Test fun retireCancelsWorkImmediatelyAndWaitsForActiveBorrowsBeforeClose() = runBlocking {
        val shutdownStarted = CompletableDeferred<Unit>()
        val releaseBorrower = CompletableDeferred<Unit>()
        val closed = AtomicBoolean(false)
        val closeCount = AtomicInteger(0)
        val lease = RuntimeLease(
            resource = "worker",
            onShutdown = {
                assertFalse(closed.get())
                shutdownStarted.complete(Unit)
            },
            onClose = {
                closed.set(true)
                closeCount.incrementAndGet()
            },
        )

        val borrowed = lease.tryBorrow()
        assertEquals("worker", borrowed)

        val retiring = launch(Dispatchers.Default) { lease.retire() }
        shutdownStarted.await()
        // New borrows are rejected once retirement starts, while close() waits for active borrows.
        assertNull(lease.tryBorrow())
        assertFalse(closed.get())

        val second = launch(Dispatchers.Default) {
            releaseBorrower.await()
            lease.releaseBorrow()
        }
        releaseBorrower.complete(Unit)
        second.join()
        retiring.join()

        assertTrue(closed.get())
        assertEquals(1, closeCount.get())
        // Re-running retire() is a safe no-op.
        lease.retire()
        assertEquals(1, closeCount.get())
    }
}
