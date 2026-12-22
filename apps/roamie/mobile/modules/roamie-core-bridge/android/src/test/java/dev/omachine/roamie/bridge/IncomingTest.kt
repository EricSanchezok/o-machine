// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import kotlin.test.AfterTest
import kotlin.test.BeforeTest
import kotlin.test.Test
import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import kotlin.test.assertNull

class IncomingTest {
    @BeforeTest fun attach() = Incoming.observe {}
    @AfterTest fun detach() = Incoming.observe(null)

    @Test fun aTapBeforeTheWindowReturnsIsSignalledWhenItCanBeVerified() {
        val notification = ConversationEntry.Notification("synthetic notification")
        var signals = 0
        Incoming.observe(null)
        Incoming.post(notification)
        assertNull(Incoming.next())
        assertFailsWith<HostFailure> { Incoming.claimConversation(notification.id) }
        Incoming.observe { signals++ }
        assertEquals(1, signals)
        assertEquals(notification.preview(), Incoming.next())
        assertEquals(notification, Incoming.claimConversation(notification.id))
        Incoming.observe(null)
        Incoming.observe { signals++ }
        assertEquals(1, signals)
        assertNull(Incoming.next())
    }

    @Test fun aDelayedConsumerCannotClaimAnotherSystemEntry() {
        val first = PairingEntry("synthetic first")
        val second = PairingEntry("synthetic second")
        val notice = ConversationEntry.Notification("synthetic notification")
        val card = ConversationEntry.Progress("a".repeat(32))
        listOf(first, second, notice, card).forEach(Incoming::post)

        assertEquals(first.preview(), Incoming.next())
        assertEquals(first.preview(), Incoming.next())
        assertFailsWith<HostFailure> { Incoming.claimTicket(second.id) }
        assertEquals(first.ticket, Incoming.claimTicket(first.id))
        assertEquals(second.preview(), Incoming.next())
        assertFailsWith<HostFailure> { Incoming.claimTicket(first.id) }
        assertEquals(second.ticket, Incoming.claimTicket(second.id))
        assertEquals(notice.preview(), Incoming.next())
        assertEquals(notice.preview(), Incoming.next())
        assertFailsWith<HostFailure> { Incoming.claimConversation(second.id) }
        assertEquals(notice, Incoming.claimConversation(notice.id))
        assertFailsWith<HostFailure> { Incoming.claimConversation(notice.id) }
        assertEquals(mapOf("kind" to "progress", "id" to card.id), Incoming.next())
        assertFailsWith<HostFailure> { Incoming.claimShare(card.id) }
        assertFailsWith<HostFailure> { Incoming.claimConversation(notice.id) }
        assertEquals(card, Incoming.claimConversation(card.id))
        assertNull(Incoming.next())
    }

    @Test fun anInvalidEntryDoesNotHideAnUnrelatedShare() {
        val share = SharedContent("shared text", emptyList())
        Incoming.post(UnavailableEntry())
        Incoming.post(share)
        assertEquals("unavailable", Incoming.next()?.get("kind"))
        assertEquals(share.preview(), Incoming.next())
        assertEquals(share, Incoming.claimShare(share.id))
        assertNull(Incoming.next())
    }
}
