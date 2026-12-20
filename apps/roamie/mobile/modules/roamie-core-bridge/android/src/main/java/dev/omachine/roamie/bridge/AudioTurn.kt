// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import dev.omachine.roamie.audio.Microphone
import dev.omachine.roamie.audio.SpeechOutput
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.coroutines.Job
import kotlinx.coroutines.async
import kotlinx.coroutines.coroutineScope
import uniffi.o_machine_roamie_ffi.SpeechCapture
import uniffi.o_machine_roamie_ffi.SpeechReading

internal class AudioTurn(
    val generation: String,
    var operation: String?,
    val preview: Boolean = false,
) {
    val playbackClaimed = AtomicBoolean()
    var interrupted = false
    var capture: SpeechCapture? = null
    @Volatile var microphone: Microphone? = null
    @Volatile var output: SpeechOutput? = null
    @Volatile var work: Job? = null

    fun silence() {
        work?.cancel()
        output?.stop()
        microphone?.silence()
    }
}

/** At most one part ahead of the device. An interruption also cancels the in-flight request. */
internal suspend fun playReading(reading: SpeechReading, output: SpeechOutput) = coroutineScope {
    val count = reading.partCount()
    var part = async { reading.synthesizePart(0u) }
    for (index in 0u until count) {
        val audio = part.await()
        if (index + 1u < count) part = async { reading.synthesizePart(index + 1u) }
        output.play(audio)
    }
    output.drain()
}
