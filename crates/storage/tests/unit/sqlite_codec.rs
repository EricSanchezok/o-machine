// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use storage::sqlite::codec::{
    i64_to_u64_sat, prefix_upper_bound, u64_to_i64_sat, usize_to_i64_sat,
};
use storage::sqlite::{TARGET_SCHEMA_VERSION, migrations};

#[test]
fn sqlite_migrations_validate_cleanly() {
    assert_eq!(TARGET_SCHEMA_VERSION, 1);
    assert!(
        migrations().validate().is_ok(),
        "rusqlite_migration schema DDL must validate cleanly"
    );
}

#[test]
fn sqlite_codec_clamps_unsigned_bounds_and_computes_exact_utf8_prefix_ranges() {
    assert_eq!(u64_to_i64_sat(0), 0);
    assert_eq!(u64_to_i64_sat(u64::MAX), i64::MAX);
    assert_eq!(usize_to_i64_sat(usize::MAX), i64::MAX);
    assert_eq!(i64_to_u64_sat(-42), 0);
    assert_eq!(i64_to_u64_sat(99), 99);

    assert_eq!(prefix_upper_bound(""), None);
    assert_eq!(prefix_upper_bound("app:"), Some("app;".to_owned()));
    assert_eq!(prefix_upper_bound("bot_"), Some("bot`".to_owned()));
    assert_eq!(prefix_upper_bound("a%"), Some("a&".to_owned()));
    assert_eq!(
        prefix_upper_bound("\u{D7FF}"),
        Some("\u{E000}".to_owned()),
        "must skip UTF-16 surrogate gap cleanly"
    );
    assert_eq!(prefix_upper_bound("\u{10FFFF}"), None);
    assert_eq!(
        prefix_upper_bound("a\u{10FFFF}"),
        Some("b".to_owned()),
        "must carry past trailing char::MAX"
    );

    let Some(upper) = prefix_upper_bound("编译") else {
        panic!("expected unicode prefix upper bound");
    };
    assert!("编译检查" >= "编译");
    assert!("编译检查" < upper.as_str());
    assert!(upper.as_str() > "编译\u{10FFFF}");
}
