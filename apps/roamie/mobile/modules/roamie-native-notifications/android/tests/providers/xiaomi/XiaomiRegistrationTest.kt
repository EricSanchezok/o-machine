// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.notifications

import com.xiaomi.mipush.sdk.MiPushClient
import com.xiaomi.mipush.sdk.MiPushCommandMessage
import org.junit.Assert.assertEquals
import org.junit.Test

class XiaomiRegistrationTest {
    private fun callback(vararg ids: String) = MiPushCommandMessage().apply {
        command = MiPushClient.COMMAND_REGISTER
        commandArguments = ids.toList()
        resultCode = 0L
    }

    @Test fun onlyTheLocalSdkCanConfirmAnAddress() {
        val local = "current-installation"
        assertEquals(XiaomiRegistration.CONFIRMED, callback(local).registrationResult(local))
        for (reported in listOf(callback(), callback(""), callback("other", local))) {
            assertEquals(XiaomiRegistration.IGNORED, reported.registrationResult(local))
        }
        assertEquals(XiaomiRegistration.IGNORED, callback(local).registrationResult(null))
        assertEquals(XiaomiRegistration.IGNORED, callback(" ").registrationResult(" "))
        val unrelated = callback(local).apply { command = "unrelated" }
        assertEquals(XiaomiRegistration.IGNORED, unrelated.registrationResult(local))
    }

    @Test fun lateFailureCannotInvalidateAnExistingRegistration() {
        val failed = callback().apply { resultCode = 1L }
        assertEquals(XiaomiRegistration.IGNORED, failed.registrationResult("current-installation"))
        assertEquals(XiaomiRegistration.FAILED, failed.registrationResult(null))
    }
}
