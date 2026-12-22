// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

/** JS can release a recording while a permission prompt or service lookup is pending. */
internal class RecordingIntent {
    private var requested: String? = null

    @Synchronized
    fun update(id: String, active: Boolean) {
        if (active) requested = id
        else if (requested == id) requested = null
    }

    @Synchronized
    fun isRequested(id: String): Boolean = id.isNotEmpty() && requested == id

    @Synchronized
    fun clear(id: String? = null): String? {
        if (id != null && id != requested) return null
        return requested.also { requested = null }
    }
}
