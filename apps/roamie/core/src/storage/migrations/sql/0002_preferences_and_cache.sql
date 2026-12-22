-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this
-- file, You can obtain one at https://mozilla.org/MPL/2.0/.

CREATE TABLE preferences (
    pairing_id BLOB PRIMARY KEY REFERENCES pairings ON DELETE CASCADE,
    voice_input_format TEXT NOT NULL
) STRICT;

CREATE TABLE bot_activity (
    pairing_id BLOB NOT NULL REFERENCES pairings ON DELETE CASCADE,
    bot_id TEXT NOT NULL,
    projection TEXT NOT NULL,
    PRIMARY KEY (pairing_id, bot_id)
) STRICT, WITHOUT ROWID;

-- Disposable media has a separate lifetime and never backs a pending message.
CREATE TABLE media_cache (
    sequence INTEGER PRIMARY KEY,
    pairing_id BLOB NOT NULL REFERENCES pairings ON DELETE CASCADE,
    blob_id TEXT NOT NULL,
    content BLOB NOT NULL CHECK (length(content) > 0),
    UNIQUE (pairing_id, blob_id)
) STRICT;
