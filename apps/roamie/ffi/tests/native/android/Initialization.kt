// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import android.app.Application
import android.content.Context
import dev.omachine.roamie.bridge.RoamieAndroid
import dev.omachine.roamie.bridge.verifierApplication

fun verifyApplicationLifetime() {
    val early = object : Context() {
        override var applicationContext: Context? = null
    }
    // Fail before library loading or JNI. A wrapper can be retried after attach.
    check(runCatching { RoamieAndroid.initialize(early) }.exceptionOrNull() is IllegalStateException)
    early.applicationContext = Context()
    check(runCatching { RoamieAndroid.initialize(early) }.exceptionOrNull() is IllegalStateException)
    val application = Application()
    early.applicationContext = application
    check(verifierApplication(early) === application)
    check(verifierApplication(application) === application)
}
