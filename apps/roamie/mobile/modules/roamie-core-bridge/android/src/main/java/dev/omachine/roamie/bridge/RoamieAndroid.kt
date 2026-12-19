// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import android.content.Context

/** Initialize in every app or extension process before opening the native runtime. */
object RoamieAndroid {
    init {
        System.loadLibrary("o_machine_roamie_ffi")
    }

    fun initialize(context: Context) {
        initializeTls(context.applicationContext)
    }

    @JvmStatic
    private external fun initializeTls(application: Context)
}
