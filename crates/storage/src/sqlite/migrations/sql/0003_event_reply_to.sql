-- This Source Code Form is subject to the terms of the Mozilla Public
-- License, v. 2.0. If a copy of the MPL was not distributed with this
-- file, You can obtain one at https://mozilla.org/MPL/2.0/.
--
-- Migration 0003: Add optional same-channel causal reply pointer to events.

ALTER TABLE events ADD COLUMN reply_to INTEGER;
