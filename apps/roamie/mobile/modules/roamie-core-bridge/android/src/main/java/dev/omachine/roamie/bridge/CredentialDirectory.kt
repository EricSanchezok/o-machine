// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

package dev.omachine.roamie.bridge

import java.io.File
import uniffi.o_machine_roamie_ffi.VaultFailure

/// A null unlock check is reserved for API 23, which predates Direct Boot.
/// Resolve the credential-protected directory only after the current user can access it.
internal class CredentialDirectory(
    private val userUnlocked: (() -> Boolean)?,
    private val noBackupFiles: () -> File
) {
    fun resolve(): File {
        if (userUnlocked?.invoke() == false) throw VaultFailure.Locked()
        return File(noBackupFiles(), "roamie-credentials")
    }
}
