// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// FlatList can only scroll to the end of its measured rows. A cold list
// may need several render batches to reach an older message. Count the
// remaining rows, since incoming messages can shift both indices together.
export type ScrollProgress = {
  attempts: number;
  closestGap: number;
  stalls: number;
};

const maxAttempts = 12;
const maxStalls = 2;

// Called only after the frame check failed. Stop after two checks without
// improvement, even if the list keeps growing. Also bound a slow trickle.
export function nextScrollAttempt(
  previous: ScrollProgress | undefined,
  rowsToMeasure: number,
): ScrollProgress | undefined {
  const attempts = (previous?.attempts ?? 0) + 1;
  const closestGap = previous?.closestGap ?? Infinity;
  const stalls = rowsToMeasure < closestGap ? 0 : (previous?.stalls ?? 0) + 1;
  if (attempts >= maxAttempts || stalls >= maxStalls) return undefined;
  return { attempts, closestGap: Math.min(closestGap, rowsToMeasure), stalls };
}
