-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this
-- file, You can obtain one at https://mozilla.org/MPL/2.0/.

CREATE TABLE pairings (
    pairing_id BLOB PRIMARY KEY CHECK (length(pairing_id) = 16),
    machine_id TEXT NOT NULL,
    source_id TEXT NOT NULL,
    display_name TEXT NOT NULL,
    planes TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0 CHECK (revision >= 0),
    cursor BLOB CHECK (length(cursor) = 8),
    UNIQUE (machine_id, source_id)
) STRICT;

-- An entry outlives its pairing until both native secrets have been erased.
CREATE TABLE retired_credentials (
    pairing_id BLOB PRIMARY KEY CHECK (length(pairing_id) = 16)
) STRICT;

CREATE TABLE history (
    pairing_id BLOB NOT NULL REFERENCES pairings ON DELETE CASCADE,
    event_id BLOB NOT NULL CHECK (length(event_id) = 8),
    local_id BLOB CHECK (length(local_id) = 16),
    projection TEXT NOT NULL,
    PRIMARY KEY (pairing_id, event_id),
    UNIQUE (pairing_id, local_id)
) STRICT, WITHOUT ROWID;

-- An independent sequence keeps submission order stable across arbitrary client IDs.
CREATE TABLE outbox (
    sequence INTEGER PRIMARY KEY,
    pairing_id BLOB NOT NULL REFERENCES pairings ON DELETE CASCADE,
    local_id BLOB NOT NULL CHECK (length(local_id) = 16),
    intent TEXT NOT NULL,
    delivery TEXT NOT NULL,
    attempts INTEGER NOT NULL CHECK (attempts BETWEEN 0 AND 4294967295),
    observed_id BLOB CHECK (length(observed_id) = 8),
    UNIQUE (pairing_id, local_id)
) STRICT;
CREATE INDEX outbox_in_order ON outbox(pairing_id, sequence);

CREATE TABLE staged_attachments (
    pairing_id BLOB NOT NULL,
    local_id BLOB NOT NULL,
    attachment_id BLOB NOT NULL CHECK (length(attachment_id) = 16),
    mime TEXT NOT NULL CHECK (length(trim(mime)) > 0),
    name TEXT,
    content BLOB NOT NULL CHECK (length(content) > 0),
    PRIMARY KEY (pairing_id, local_id, attachment_id),
    FOREIGN KEY (pairing_id, local_id) REFERENCES outbox(pairing_id, local_id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
