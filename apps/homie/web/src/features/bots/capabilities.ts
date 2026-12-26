import type { BotCapabilityGroupItem, BotMountedScope } from '@/bridge/generated';

export type CapabilityEdit = { kind: 'all' } | { kind: 'selected'; groups: string[] };

// The catalog tells us which switches to show. Only the saved policy and
// explicit edits decide which permissions survive a missing or late catalog.
export function selectedCapabilities(
  scope: BotMountedScope,
  catalog: readonly BotCapabilityGroupItem[],
  edit: CapabilityEdit | null,
): string[] {
  if (edit?.kind === 'selected') return edit.groups;
  if (!edit && scope.kind === 'allow_list') {
    const workspace = new Set(
      catalog.filter((group) => group.isWorkspace).map((group) => group.name),
    );
    return scope.groups.filter((name) => !workspace.has(name));
  }
  return catalog.filter((group) => !group.isWorkspace).map((group) => group.name);
}

// Project-only changes let the host resolve the mount from the current Bot.
// An empty list means the operator explicitly deselected every capability.
export function capabilityPatch(edit: CapabilityEdit | null, projectBound: boolean) {
  return {
    capabilityGroups: edit?.kind === 'selected' ? edit.groups : null,
    clearCapabilityRestriction: edit?.kind === 'all' && !projectBound,
  };
}
