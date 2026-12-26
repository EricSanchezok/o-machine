import { Suspense, useMemo } from 'react';
import { selectExtensions, useHomieStore } from '@/bridge/store';
import { CapabilitiesIcon } from '@/design/icons';
import { Button, EmptyState, Select, Skeleton } from '@/design/primitives';
import { extensionInstances } from '@/features/extensions/views/instances';
import {
  extensionMatchesSlot,
  matchesInterfacePrefix,
  resolveExtensionSlotMeta,
} from '@/features/extensions/views/registry';

export interface ExtensionViewHostProps {
  slotId: string;
}

/**
 * Resolves a registered L1 `InterfaceContract` view and injects the live matched `ExtensionItem`
 * + stably memoized `ControlServiceItem[]` from `HomieStore`.
 */
export function ExtensionViewHost({ slotId }: ExtensionViewHostProps) {
  const extensionItems = useHomieStore(selectExtensions);
  const controlServices = useHomieStore((s) => s.extensions.controlServices);
  const spec = resolveExtensionSlotMeta(slotId);

  const tab = `ext:${slotId}` as const;
  const selectedNamespace = useHomieStore((s) => s.extensionNamespaces[tab]);
  const setActiveTab = useHomieStore((s) => s.setActiveTab);
  const services = useMemo(
    () =>
      spec
        ? controlServices.filter((service) =>
            matchesInterfacePrefix(service.interface, spec.matchInterface),
          )
        : [],
    [controlServices, spec],
  );
  const instances = useMemo(
    () => extensionInstances(services, extensionItems),
    [services, extensionItems],
  );
  const active = spec?.aggregateServices
    ? null
    : (instances.find((instance) => instance.namespace === selectedNamespace) ?? instances[0]);
  const namespace = active?.namespace ?? null;

  // Offline extensions still offer configuration. Never use this fallback for a live service.
  const extension = useMemo(() => {
    if (active) return active.extension;
    if (!spec) return null;
    const matches = extensionItems.filter((ext) =>
      extensionMatchesSlot(ext, controlServices, spec),
    );
    return matches.find((ext) => ext.management === 'supervised') ?? matches[0] ?? null;
  }, [active, controlServices, extensionItems, spec]);

  if (!spec) {
    return (
      <EmptyState
        icon={<CapabilitiesIcon className="h-7 w-7" />}
        label="暂时无法打开此扩展"
        className="h-full"
      />
    );
  }

  if (selectedNamespace && !spec.aggregateServices && selectedNamespace !== namespace) {
    return (
      <EmptyState
        label="所选扩展暂时未连接"
        className="h-full"
        action={
          active ? (
            <Button variant="soft" onClick={() => setActiveTab(tab, active.namespace)}>
              切换到{active.label}
            </Button>
          ) : undefined
        }
      />
    );
  }
  const Component = spec.component;

  return (
    <Suspense
      fallback={
        <div className="mx-auto max-w-4xl space-y-4 p-6">
          <Skeleton className="h-24 rounded-lg" />
          <Skeleton className="h-48 rounded-lg" />
        </div>
      }
    >
      <div className="flex h-full min-h-0 flex-col">
        {active && instances.length > 1 ? (
          <div className="flex shrink-0 items-center gap-3 px-6 pt-4 text-xs text-secondary">
            <span>{spec.label}</span>
            <Select
              label={`切换${spec.label}实例`}
              value={active.namespace}
              onValueChange={(namespace) => setActiveTab(tab, namespace)}
              options={instances.map((item) => ({ value: item.namespace, label: item.label }))}
              className="max-w-xs"
            />
          </div>
        ) : null}
        <div className="min-h-0 flex-1">
          <Component
            key={JSON.stringify([slotId, namespace, extension?.id])}
            namespace={namespace}
            extension={extension}
            services={services}
          />
        </div>
      </div>
    </Suspense>
  );
}
