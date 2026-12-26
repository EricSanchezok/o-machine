import type { ExtensionSignalEvent } from '@/bridge/generated';

const empty: readonly ExtensionSignalEvent[] = [];

// The native snapshot is a bounded window. A rollover can keep its length
// unchanged, and a reconnect can replay already-seen items.
export function newSignals(
  before: readonly ExtensionSignalEvent[],
  after: readonly ExtensionSignalEvent[],
): readonly ExtensionSignalEvent[] {
  if (before === after || !after.length) return empty;
  const seen = new Set(before.map((item) => item.id));
  return after.filter((item) => {
    if (seen.has(item.id)) return false;
    seen.add(item.id);
    return true;
  });
}
