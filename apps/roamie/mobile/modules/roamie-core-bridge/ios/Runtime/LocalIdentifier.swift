// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Foundation

/// Mobile attachment and delivery contracts use nonzero decimal identifiers.
func localIdentifier() -> String {
    let high = UInt64.random(in: 1_000_000_000_000_000_000..<10_000_000_000_000_000_000)
    let low = UInt64.random(in: 0..<10_000_000_000_000_000_000)
    return String(high) + String(format: "%019llu", low)
}
