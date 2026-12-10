import { Suspense } from 'react';
import { useHomieStore } from '@/bridge/store';
import { CapabilitiesIcon } from '@/design/icons';
import { EmptyState, Skeleton } from '@/design/primitives';
import {
  extensionMatchesSlot,
  matchesInterfacePrefix,
  resolveExtensionSlotMeta,
} from '@/features/extensions/views/registry';

export interface ExtensionViewHostProps {
  slotId: string;
}

/**
 * Resolves a registered L1 `InterfaceContract` view from `EXTENSION_L1_REGISTRY` and injects the
 * live matched `ExtensionItem` + `ControlServiceItem[]` from `HomieStore`.
 */
export default function ExtensionViewHost({ slotId }: ExtensionViewHostProps) {
  const extensions = useHomieStore((s) => s.extensions);
  const spec = resolveExtensionSlotMeta(slotId);

  if (!spec) {
    return (
      <EmptyState
        icon={<CapabilitiesIcon className="h-7 w-7" />}
        label={`未注册的扩展视图 (${slotId})`}
        className="h-full"
      />
    );
  }

  const matchedExtension =
    extensions.extensions.find((ext) =>
      extensionMatchesSlot(ext, extensions.controlServices, spec),
    ) ?? null;
  const matchedServices = extensions.controlServices.filter((svc) =>
    matchesInterfacePrefix(svc.interface, spec.matchInterface),
  );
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
        description={spec.description}
        extension={matchedExtension}
        services={matchedServices}
      />
    </Suspense>
  );
}
