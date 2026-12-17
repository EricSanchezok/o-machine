import { Suspense, useMemo } from 'react';
import type { ControlServiceItem, ExtensionItem } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { CapabilitiesIcon } from '@/design/icons';
import { EmptyState, Skeleton } from '@/design/primitives';
import {
  extensionMatchesSlot,
  matchesInterfacePrefix,
  resolveExtensionSlotMeta,
} from '@/features/extensions/views/registry';

export interface ExtensionViewProps {
  slotId: string;
  label: string;
  extension: ExtensionItem | null;
  services: ControlServiceItem[];
}

export interface ExtensionViewHostProps {
  slotId: string;
}

/**
 * Resolves a registered L1 `InterfaceContract` view and injects the live matched `ExtensionItem`
 * + stably memoized `ControlServiceItem[]` from `HomieStore`.
 */
export function ExtensionViewHost({ slotId }: ExtensionViewHostProps) {
  const extensionItems = useHomieStore((s) => s.extensions.extensions);
  const controlServices = useHomieStore((s) => s.extensions.controlServices);
  const spec = resolveExtensionSlotMeta(slotId);

  const matchedExtension = useMemo(() => {
    if (!spec) return null;
    const matches = extensionItems.filter((ext) =>
      extensionMatchesSlot(ext, controlServices, spec),
    );
    return matches.find((ext) => ext.management === 'supervised') ?? matches[0] ?? null;
  }, [controlServices, extensionItems, spec]);

  const rawMatchedServices = useMemo(() => {
    if (!spec) return [];
    return controlServices.filter((svc) =>
      matchesInterfacePrefix(svc.interface, spec.matchInterface),
    );
  }, [controlServices, spec]);

  // Keep `services` reference identity stable across unrelated store ticks unless namespaces change.
  const serviceSignature = rawMatchedServices.map((svc) => svc.namespace).join('\0');
  // biome-ignore lint/correctness/useExhaustiveDependencies: stabilize `services` identity strictly by matched namespace list
  const matchedServices = useMemo(() => rawMatchedServices, [serviceSignature]);

  if (!spec) {
    return (
      <EmptyState
        icon={<CapabilitiesIcon className="h-7 w-7" />}
        label={`未注册的扩展视图 (${slotId})`}
        className="h-full"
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
      <Component
        slotId={spec.slotId}
        label={spec.label}
        extension={matchedExtension}
        services={matchedServices}
      />
    </Suspense>
  );
}
