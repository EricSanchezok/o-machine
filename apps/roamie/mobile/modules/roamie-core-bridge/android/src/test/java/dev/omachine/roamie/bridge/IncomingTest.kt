// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNull

class IncomingTest {
    @Test fun aDelayedConsumerCannotTakeTheNextPairingOrNotification() {
        val first = mapOf("kind" to "pair", "id" to "one")
        val second = mapOf("kind" to "pair", "id" to "two")
        val notice = mapOf("kind" to "notification", "id" to "three")
        Incoming.post(first, ticket = "synthetic first")
        Incoming.post(second, ticket = "synthetic second")
        Incoming.post(notice, hint = "synthetic notification")

        assertEquals(first, Incoming.next())
        assertEquals(first, Incoming.next())
        assertFailsWith<HostFailure> { Incoming.takeTicket("two") }
        assertEquals("synthetic first", Incoming.takeTicket("one"))
        assertEquals(second, Incoming.next())
        assertFailsWith<HostFailure> { Incoming.takeTicket("one") }
        assertEquals("synthetic second", Incoming.takeTicket("two"))
        assertEquals(notice, Incoming.next())
        assertEquals(notice, Incoming.next())
        assertFailsWith<HostFailure> { Incoming.takeNotification("two") }
        assertEquals("synthetic notification", Incoming.takeNotification("three"))
        assertFailsWith<HostFailure> { Incoming.takeNotification("three") }
        assertNull(Incoming.next())
    }
}
