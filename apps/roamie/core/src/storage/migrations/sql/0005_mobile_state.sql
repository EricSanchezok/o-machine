-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this
-- file, You can obtain one at https://mozilla.org/MPL/2.0/.

-- A replacement pairing, even on the same machine and channel, starts fresh.
CREATE TABLE launch_selection (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    pairing_id BLOB NOT NULL REFERENCES pairings ON DELETE CASCADE
) STRICT;

-- An empty recipient is the paired channel. Bot IDs are non-empty.
-- Editing replaces the submission key. A delayed save can never resurrect a sent draft.
CREATE TABLE compositions (
    pairing_id BLOB NOT NULL REFERENCES pairings ON DELETE CASCADE,
    recipient TEXT NOT NULL,
    local_id BLOB NOT NULL CHECK (length(local_id) = 16),
    content TEXT NOT NULL,
    reply_to BLOB CHECK (reply_to IS NULL OR length(reply_to) = 8),
    awaiting_receipt INTEGER NOT NULL DEFAULT 0 CHECK (awaiting_receipt IN (0, 1)),
    PRIMARY KEY (pairing_id, recipient),
    UNIQUE (pairing_id, local_id),
    CHECK (recipient = '' OR reply_to IS NULL),
    CHECK (recipient <> '' OR awaiting_receipt = 0)
) STRICT;
