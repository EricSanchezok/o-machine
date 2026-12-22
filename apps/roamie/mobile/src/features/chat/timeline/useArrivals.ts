// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useState } from 'react';
import { arrivingRows } from './conversation';

// Reopening or reconnecting starts with an existing window, not a batch of
// incoming messages. Only animate entries appended while following the tail.
export function useArrivals(rows: readonly { key: string }[] | undefined) {
  const [tail, setTail] = useState(() => ({ rows, entering: new Set<string>() }));
  if (tail.rows !== rows) {
    setTail({ rows, entering: rows ? arrivingRows(tail.rows, rows) : new Set<string>() });
  }
  return tail.entering;
}
