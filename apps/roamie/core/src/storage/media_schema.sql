-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this
-- file, You can obtain one at https://mozilla.org/MPL/2.0/.

CREATE TABLE media_cache (
    sequence INTEGER PRIMARY KEY,
    pairing_id BLOB NOT NULL CHECK (length(pairing_id) = 16),
    blob_id TEXT NOT NULL,
    rendition TEXT NOT NULL,
    digest TEXT,
    content BLOB NOT NULL CHECK (length(content) > 0),
    UNIQUE (pairing_id, blob_id, rendition)
) STRICT;

CREATE INDEX media_eviction_order ON media_cache(pairing_id, sequence);
