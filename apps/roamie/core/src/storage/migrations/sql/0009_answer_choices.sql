-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this
-- file, You can obtain one at https://mozilla.org/MPL/2.0/.

-- Writing replaces the sequence so eviction follows edits, independent of device time.
CREATE TABLE answer_choices (
    sequence INTEGER PRIMARY KEY,
    pairing_id BLOB NOT NULL REFERENCES pairings ON DELETE CASCADE,
    occurrence TEXT NOT NULL,
    choices BLOB NOT NULL CHECK (length(choices) <= 32768),
    UNIQUE (pairing_id, occurrence)
) STRICT;

CREATE INDEX answer_choices_by_pairing ON answer_choices(pairing_id, sequence DESC);
