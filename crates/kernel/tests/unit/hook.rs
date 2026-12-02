// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `StaticSlot` constructors and `DynamicInjector` UTF-8 byte-quota enforcement.

use kernel::runtime::{DynamicInjector, StaticSlot};

#[test]
fn dynamic_injector_enforces_strict_byte_quota_and_ignores_blank_strings() {
    let slot = StaticSlot::new("01-identity", "You are Emily.");
    assert_eq!(slot.slot_id, "01-identity");

    let mut injector = DynamicInjector::new(10);
    assert_eq!(injector.remaining_bytes(), 10);
    assert!(injector.push_text("   \n\t  "));
    assert_eq!(injector.remaining_bytes(), 10);

    assert!(injector.push_text("  hello  "));
    assert_eq!(injector.remaining_bytes(), 5);

    // 6 bytes > 5 remaining -> rejected without consuming quota.
    assert!(!injector.push_text("123456"));
    assert_eq!(injector.remaining_bytes(), 5);

    // Exact 5-byte fit succeeds.
    assert!(injector.push_text("world"));
    assert_eq!(injector.remaining_bytes(), 0);
}
