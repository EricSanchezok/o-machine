-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this
-- file, You can obtain one at https://mozilla.org/MPL/2.0/.

-- Only one local conversation can own the lock-screen surface at a time.
-- The link changes on replacement, even for the same recipient.
CREATE TABLE progress_pin (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    reference BLOB NOT NULL CHECK (length(reference) = 16),
    pairing_id BLOB NOT NULL REFERENCES pairings ON DELETE CASCADE,
    bot_id TEXT CHECK (bot_id <> ''),
    started_at_ms INTEGER NOT NULL CHECK (started_at_ms >= 0),
    observed_at_ms INTEGER NOT NULL CHECK (observed_at_ms >= started_at_ms),
    running INTEGER NOT NULL CHECK (running IN (0, 1))
) STRICT;
