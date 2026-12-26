// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// Preserve literal names. Add a short ID only for missing or ambiguous names,
// and keep the full ID for routing even when only the suffix is displayed.
export function directoryLabels(
  names: ReadonlyMap<string, string>,
  {
    fallback,
    reserved,
    useIdAsName = false,
  }: { fallback?: string; reserved?: string; useIdAsName?: boolean },
) {
  const hasName = (id: string, name: string) => !!name.trim() && (useIdAsName || name !== id);
  const nameCounts = new Map<string, number>();
  if (reserved) nameCounts.set(reserved, 1);
  for (const [id, name] of names) {
    if (hasName(id, name)) nameCounts.set(name, (nameCounts.get(name) ?? 0) + 1);
  }

  const labels = new Map(names);
  const ambiguous: { id: string; prefix: string; suffix: string }[] = [];
  const suffixCounts = new Map<string, number>();
  for (const [id, name] of names) {
    const named = hasName(id, name);
    if (named && nameCounts.get(name) === 1) continue;
    const title = named ? name : fallback;
    const suffix = Array.from(id).slice(-6).join('');
    suffixCounts.set(suffix, (suffixCounts.get(suffix) ?? 0) + 1);
    ambiguous.push({ id, prefix: title ? `${title} · ` : '', suffix });
  }

  const taken = new Set(nameCounts.keys());
  for (const { id, prefix, suffix } of ambiguous) {
    const shortLabel = prefix + suffix;
    const canShorten = suffixCounts.get(suffix) === 1 && !taken.has(shortLabel);
    const candidate = canShorten ? shortLabel : prefix + id;
    // A literal name may even contain another entry's full identifier.
    let label = candidate;
    for (let ordinal = 2; taken.has(label); ordinal++) label = `${candidate} (${ordinal})`;
    labels.set(id, label);
    taken.add(label);
  }
  return labels;
}
