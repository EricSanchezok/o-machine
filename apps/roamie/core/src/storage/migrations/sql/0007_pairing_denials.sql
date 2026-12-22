-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this
-- file, You can obtain one at https://mozilla.org/MPL/2.0/.

-- A terminal server decision belongs to this installation of the channel.
-- Absence of a denial preserves existing offline access across the upgrade.
CREATE TABLE pairing_denials (
    pairing_id BLOB PRIMARY KEY REFERENCES pairings ON DELETE CASCADE,
    authentication TEXT NOT NULL CHECK (authentication IN ('"revoked"', '"expired"', '"identity_mismatch"'))
) STRICT, WITHOUT ROWID;
