// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.app.Application
import android.content.ComponentCallbacks
import androidx.test.platform.app.InstrumentationRegistry
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import uniffi.o_machine_roamie_ffi.AudioRequest
import uniffi.o_machine_roamie_ffi.AudioSink

/** Exercise the generated Kotlin handle lifetime barrier on the oldest supported
 * Android runtime. The instrumentation application owns a separate data directory.
 */
class RuntimeStartupTest {
    private val silent = object : AudioSink {
        override fun dispatch(request: AudioRequest) = error("Unexpected audio at launch")
    }

    @Test fun startupFailureReleasesTheWorkerBeforeRetry() {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val refused = IllegalStateException("Simulated interrupted callback registration")
        val application = object : Application() {
            init { attachBaseContext(context) }
            var attempts = 0
            var callbacks = 0

            override fun registerComponentCallbacks(callback: ComponentCallbacks) {
                super.registerComponentCallbacks(callback)
                callbacks++
                if (++attempts == 1) throw refused
            }

            override fun unregisterComponentCallbacks(callback: ComponentCallbacks) {
                super.unregisterComponentCallbacks(callback)
                callbacks--
            }
        }
        val host = RuntimeHost(application, silent) {}
        runBlocking {
            try {
                withTimeout(15_000) {
                    val failure = runCatching { host.initialize() }.exceptionOrNull()
                    assertTrue(failure === refused)
                    assertEquals(0, application.callbacks)
                    assertTrue(runCatching { host.withRuntime { it } }.exceptionOrNull() is HostFailure)
                    host.initialize()
                    host.initialize()
                    assertEquals(2, application.attempts)
                    assertEquals(1, application.callbacks)
                    assertTrue(JSONObject(host.withRuntime { it.homeView() }).isNull("session"))
                }
            } finally {
                host.shutdown().join()
            }
        }
        assertEquals(0, application.callbacks)
    }

    @Test fun opensAnUnpairedHomeWithoutAnInvitation() {
        val context = InstrumentationRegistry.getInstrumentation().targetContext
        val host = RuntimeHost(context.applicationContext as Application, silent) {}
        runBlocking {
            try {
                withTimeout(15_000) {
                    host.initialize()
                    val home = JSONObject(host.withRuntime { it.homeView() })
                    assertEquals(0, home.getJSONArray("machines").length())
                    assertTrue(home.isNull("active"))
                    assertTrue(home.isNull("session"))
                }
            } finally {
                host.shutdown().join()
            }
        }
    }
}
