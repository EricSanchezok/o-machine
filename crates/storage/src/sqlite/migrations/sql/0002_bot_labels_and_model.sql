-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this
-- file, You can obtain one at https://mozilla.org/MPL/2.0/.
--
-- Migration 0002: Per-Bot model/reasoning overrides and indexed Bot process labels (`K1` + `K3`).

ALTER TABLE bots ADD COLUMN model            TEXT;
ALTER TABLE bots ADD COLUMN reasoning_effort TEXT;
ALTER TABLE bots ADD COLUMN labels_json      TEXT NOT NULL DEFAULT '{}';

CREATE TABLE bot_labels (
    bot_id TEXT NOT NULL REFERENCES bots(id) ON DELETE CASCADE,
    key    TEXT NOT NULL,
    value  TEXT NOT NULL,
    PRIMARY KEY (bot_id, key)
) STRICT;

CREATE INDEX idx_bot_labels_kv
    ON bot_labels (key, value, bot_id);
