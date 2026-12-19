// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.app.Application
import android.content.Context

// The verifier holds a global reference for the lifetime of the process.
internal fun verifierApplication(context: Context): Application =
    context as? Application
        ?: context.applicationContext as? Application
        ?: error("Roamie needs the process Application. Retry initialization once it is available.")

/** Initialize in every app or extension process before opening the native runtime. */
object RoamieAndroid {
    fun initialize(context: Context) {
        val application = verifierApplication(context)
        System.loadLibrary("o_machine_roamie_ffi")
        initializeTls(application)
    }

    @JvmStatic
    private external fun initializeTls(application: Application)
}
