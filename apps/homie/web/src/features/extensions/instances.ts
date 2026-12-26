import type { ControlServiceItem, ExtensionItem } from '@/bridge/generated';

export const WORKSPACE_INTERFACE = 'workspace@1';

export function matchesInterfacePrefix(iface: string | null | undefined, prefix: string): boolean {
  if (!iface) return false;
  return iface === prefix || iface.startsWith(`${prefix}.`);
}

export interface ExtensionViewProps {
  extension: ExtensionItem | null;
  namespace: string | null;
  /** Only aggregated views (workspace) consume the full service set. */
  services: ControlServiceItem[];
}

/** A control service and its configuration must always identify the same installed extension. */
export function extensionInstances(services: ControlServiceItem[], extensions: ExtensionItem[]) {
  const owners = new Map<string, ExtensionItem>();
  for (const extension of extensions) {
    for (const name of extension.controlNamespaces) owners.set(name, extension);
  }

  const instances = services.map(({ namespace }) => {
    const extension = owners.get(namespace) ?? null;
    return { namespace, extension, label: extension?.name.trim() || namespace };
  });
  const names = new Set<string>();
  const repeated = new Set<string>();
  for (const item of instances) {
    if (names.has(item.label)) repeated.add(item.label);
    names.add(item.label);
  }
  for (const item of instances) {
    if (repeated.has(item.label)) item.label += ` · ${item.namespace}`;
  }
  return instances.sort(
    (a, b) =>
      Number(b.extension?.management === 'supervised') -
        Number(a.extension?.management === 'supervised') || a.namespace.localeCompare(b.namespace),
  );
}
