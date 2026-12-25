// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// Keep the output choice and private listening expectation scoped to one call.
// Port identifiers are valid only for that call lifetime.
public struct CallOutputLost: Error {}

struct CallOutput {
    private var preferred = "auto"
    private var accessoryExpected = false

    mutating func select(_ id: String, accessoryConnected: Bool) {
        preferred = id
        accessoryExpected = id == "auto" && accessoryConnected
    }

    mutating func observeAccessory() {
        if preferred == "auto" { accessoryExpected = true }
    }

    mutating func resume(available: [AudioRoute], accessoryConnected: Bool) throws -> String {
        guard available.contains(where: { $0.id == preferred }),
              !accessoryExpected || accessoryConnected else { throw CallOutputLost() }
        if accessoryConnected { observeAccessory() }
        return preferred
    }
}
