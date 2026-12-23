-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this
-- file, You can obtain one at https://mozilla.org/MPL/2.0/.

-- Only messages containing files have search text. A caption belongs to
-- the message and is stored once, even for a large album.
CREATE TABLE attachment_sources (
    pairing_id BLOB NOT NULL,
    event_id BLOB NOT NULL,
    created_at_ms INTEGER NOT NULL,
    search_text TEXT NOT NULL,
    PRIMARY KEY (pairing_id, event_id),
    FOREIGN KEY (pairing_id, event_id) REFERENCES history ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE TABLE message_attachments (
    pairing_id BLOB NOT NULL,
    event_id BLOB NOT NULL,
    part_index INTEGER NOT NULL CHECK (part_index >= 0),
    category TEXT NOT NULL,
    search_name TEXT NOT NULL,
    metadata TEXT NOT NULL,
    PRIMARY KEY (pairing_id, event_id DESC, part_index),
    FOREIGN KEY (pairing_id, event_id) REFERENCES attachment_sources ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

CREATE INDEX attachments_by_category
ON message_attachments(pairing_id, category, event_id DESC, part_index);

-- Opening an existing store must not have to parse its entire history.
-- A row disappears once this pairing's final legacy batch commits.
CREATE TABLE attachment_backfill (
    pairing_id BLOB PRIMARY KEY REFERENCES pairings ON DELETE CASCADE,
    through BLOB NOT NULL CHECK (length(through) = 8)
) STRICT, WITHOUT ROWID;

INSERT INTO attachment_backfill(pairing_id, through)
SELECT pairing_id, X'FFFFFFFFFFFFFFFF' FROM pairings;
