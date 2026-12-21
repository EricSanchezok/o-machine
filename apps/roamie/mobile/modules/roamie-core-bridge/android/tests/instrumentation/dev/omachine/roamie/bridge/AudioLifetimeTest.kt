// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.


package dev.omachine.roamie.bridge

import android.os.Build
import androidx.test.platform.app.InstrumentationRegistry
import dev.omachine.roamie.audio.Microphone
import dev.omachine.roamie.audio.SpeechOutput
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.launch
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Test

/** Exercise real Android audio handles. Use the microphone test only on a muted emulator. */
class AudioLifetimeTest {
    @Test fun interruptedPlaybackCanCloseDuringWriteAndDrain() = runBlocking {
        withTimeout(15_000) {
            repeat(12) {
                val playing = CountDownLatch(1)
                val wave = silentWave()
                SpeechOutput { playing.countDown() }.use { output ->
                    val writer = launch(Dispatchers.IO) { output.play(wave) }
                    assertTrue(playing.await(3, TimeUnit.SECONDS))
                    val drain = launch(Dispatchers.IO) { output.drain() }
                    output.stop()
                    output.close()
                    writer.join()
                    drain.join()
                    assertTrue(wave.all { it == 0.toByte() })
                    val late = silentWave()
                    output.play(late)
                    assertTrue(late.all { it == 0.toByte() })
                }
            }
        }
    }

    @Test fun stalledFrameDoesNotSkipTeardownOrBlockTheNextRecording() {
        assumeTrue(InstrumentationRegistry.getArguments().getString("isolatedAudio") == "1")
        check(Build.HARDWARE == "ranchu") { "Use a muted Android emulator" }
        val frame = CountDownLatch(1)
        val resume = CountDownLatch(1)
        val returned = CountDownLatch(1)
        val microphone = Microphone.start({ _, _ ->
            frame.countDown()
            resume.await(5, TimeUnit.SECONDS)
            returned.countDown()
            false
        }, {})
        try {
            assertTrue(frame.await(3, TimeUnit.SECONDS))
            microphone.close()
            assertTrue(returned.count == 1L)
        } finally {
            resume.countDown()
            microphone.close()
        }
        assertTrue(returned.await(3, TimeUnit.SECONDS))
        val next = CountDownLatch(1)
        Microphone.start({ _, _ -> next.countDown(); false }, {}).use {
            assertTrue(next.await(3, TimeUnit.SECONDS))
        }
    }

    private fun silentWave(): ByteArray {
        val bytes = ByteArray(44 + 24_000 * 2 * 2)
        ByteBuffer.wrap(bytes).order(ByteOrder.LITTLE_ENDIAN)
            .putInt(24, 24_000)
            .putInt(40, bytes.size - 44)
        return bytes
    }
}
