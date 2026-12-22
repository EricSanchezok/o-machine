-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this
-- file, You can obtain one at https://mozilla.org/MPL/2.0/.

-- Only normalized server endpoints belong here. The native vault owns the bearer.
CREATE TABLE pairing_routes (
    pairing_id BLOB PRIMARY KEY REFERENCES pairings ON DELETE CASCADE,
    endpoints TEXT NOT NULL
) STRICT;

-- Reserve a unique native slot before writing it. A committed pairing consumes the reservation.
CREATE TABLE pending_enrollments (
    pairing_id BLOB PRIMARY KEY CHECK (length(pairing_id) = 16)
) STRICT;
