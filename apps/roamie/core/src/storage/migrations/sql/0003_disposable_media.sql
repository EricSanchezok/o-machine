-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this
-- file, You can obtain one at https://mozilla.org/MPL/2.0/.

-- Only reproducible downloads lived here. Pending uploads remain with their outbox rows.
DROP TABLE media_cache;

-- A retired namespace stays unreachable even if the cache is temporarily unavailable.
CREATE TABLE retired_media (
    pairing_id BLOB PRIMARY KEY CHECK (length(pairing_id) = 16)
) STRICT;
