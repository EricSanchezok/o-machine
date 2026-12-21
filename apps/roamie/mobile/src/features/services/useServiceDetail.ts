// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useState } from 'react';

type ServiceList = { value?: readonly unknown[]; loading: boolean };
type Selection<T> = { rows: readonly unknown[]; detail: T };

// A refreshed list can contain the same IDs with different permissions or
// contents. Only the exact snapshot that opened the detail can display it.
export function visibleServiceDetail<T>(page: ServiceList, selection?: Selection<T>) {
  if (page.loading || !selection || selection.rows !== page.value) return undefined;
  return selection.detail;
}

export function useServiceDetail<T>(page: ServiceList) {
  const [selection, setSelection] = useState<Selection<T>>();
  const rows = page.value;
  function setDetail(detail?: T) {
    setSelection(rows && detail !== undefined ? { rows, detail } : undefined);
  }
  return [visibleServiceDetail(page, selection), setDetail] as const;
}
