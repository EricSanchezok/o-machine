-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this
-- file, You can obtain one at https://mozilla.org/MPL/2.0/.

-- Only encrypted device addresses and one-way capability verifiers persist.
CREATE TABLE IF NOT EXISTS routes (
    registration TEXT PRIMARY KEY,
    administrator TEXT NOT NULL,
    sender TEXT NOT NULL,
    challenge TEXT NOT NULL,
    address BLOB NOT NULL,
    language TEXT NOT NULL,
    confirmed_at_ms INTEGER,
    expires_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS route_expirations ON routes(expires_at_ms);

CREATE TABLE IF NOT EXISTS deliveries (
    registration TEXT NOT NULL REFERENCES routes(registration) ON DELETE CASCADE,
    delivery TEXT NOT NULL,
    outcome TEXT NOT NULL,
    attempt_id TEXT NOT NULL,
    attempts INTEGER NOT NULL CHECK(attempts BETWEEN 1 AND 4),
    retry_after_ms INTEGER NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    PRIMARY KEY(registration, delivery)
) STRICT;
CREATE INDEX IF NOT EXISTS delivery_expirations ON deliveries(expires_at_ms);

CREATE TABLE IF NOT EXISTS limits (
    scope TEXT PRIMARY KEY,
    used INTEGER NOT NULL,
    resets_at_ms INTEGER NOT NULL
) STRICT;
CREATE INDEX IF NOT EXISTS expired_limits ON limits(resets_at_ms);

CREATE TABLE IF NOT EXISTS relay_metadata (
    id INTEGER PRIMARY KEY CHECK(id = 1),
    storage_key_verifier TEXT NOT NULL
) STRICT;
