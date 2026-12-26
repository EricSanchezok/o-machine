// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.audio

class CallOutputLost : IllegalStateException()

/** The user's output choice and expectation of private listening last for the entire call. */
internal class CallOutput {
    private var preferred: String? = null
    private var accessoryExpected = false

    fun select(id: String, accessoryConnected: Boolean) {
        preferred = id
        accessoryExpected = id == "auto" && accessoryConnected
    }

    fun observeAccessory() {
        if (preferred == null || preferred == "auto") accessoryExpected = true
    }

    fun isOutputLost(available: List<AudioRoute>, accessoryConnected: Boolean): Boolean {
        val id = preferred
        if (id != null && available.none { it.id == id }) return true
        return accessoryExpected && !accessoryConnected
    }

    /** A selection request can succeed before the hardware has changed. */
    fun accepts(actual: AudioRoute): Boolean {
        val privateOutput = actual.name == "wired" || actual.name == "bluetooth"
        if (accessoryExpected) return privateOutput
        return when (val selected = preferred) {
            null -> actual.name == "speaker" || privateOutput
            "auto" -> privateOutput || actual.name == "speaker" || actual.name == "earpiece"
            else -> selected == actual.id
        }
    }

    /** Repair an automatic choice only when its destination is unambiguous. */
    fun recoveryTarget(available: List<AudioRoute>): AudioRoute? {
        if (preferred != null) return null
        return available.singleOrNull { accepts(it) && (accessoryExpected || it.name == "speaker") }
    }

    fun resume(available: List<AudioRoute>, accessoryConnected: Boolean): String? {
        if (isOutputLost(available, accessoryConnected)) throw CallOutputLost()
        if (accessoryConnected) observeAccessory()
        return preferred
    }
}
