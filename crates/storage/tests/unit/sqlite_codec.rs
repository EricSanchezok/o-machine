// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use storage::sqlite::migrations;

#[test]
fn sqlite_migrations_validate_cleanly() {
    assert!(
        migrations().validate().is_ok(),
        "rusqlite_migration schema DDL must validate cleanly"
    );
}
