import { type ComponentType, lazy } from 'react';
import type {
  ControlServiceItem,
  ExtensionHealth,
  ExtensionItem,
  ExtensionsSnapshot,
  LocalWorkspaceState,
} from '@/bridge/generated';
import {
  EmbodiedIcon,
  FolderIcon,
  McpIcon,
  MemoryIcon,
  SchedulerIcon,
  TodoIcon,
} from '@/design/icons';
import type { ExtensionViewProps } from '@/features/extensions/views/instances';

export interface ExtensionSlotSpec {
  aggregateServices?: boolean;
  slotId: string;
  label: string;
  /** Versioned InterfaceContract prefix matched against `ControlServiceItem.interface` or `ExtensionItem.provides`. */
  matchInterface: string;
  icon: ComponentType<{ className?: string }>;
  component: ComponentType<ExtensionViewProps>;
}

const WorkspaceExtensionView = lazy(
  () => import('@/features/extensions/views/WorkspaceExtensionView'),
);
const TodoExtensionView = lazy(() => import('@/features/extensions/views/TodoExtensionView'));
const McpExtensionView = lazy(() => import('@/features/extensions/views/mcp/McpExtensionView'));
const MemoryExtensionView = lazy(
  () => import('@/features/extensions/views/memory/MemoryExtensionView'),
);
const SchedulerExtensionView = lazy(
  () => import('@/features/extensions/views/scheduler/SchedulerExtensionView'),
);
const EmbodiedExtensionView = lazy(
  () => import('@/features/extensions/views/embodied/EmbodiedExtensionView'),
);

/**
 * Pluggable L1 Interface-Contract View Router.
 *
 * Dispatches strictly by versioned O-Machine `InterfaceContract` family (`workspace@1`, `todo@1`,
 * `mcp@1`, `memory@1`, `scheduler@1`, `embodied@1`) so both first-party and third-party
 * implementations receive dedicated views automatically without overriding extension-declared names
 * or descriptions.
 */
const EXTENSION_L1_REGISTRY: readonly ExtensionSlotSpec[] = [
  {
    slotId: 'workspace',
    aggregateServices: true,
    label: '工作区',
    matchInterface: 'workspace@1',
    icon: FolderIcon,
    component: WorkspaceExtensionView,
  },
  {
    slotId: 'todo',
    label: '待办清单',
    matchInterface: 'todo@1',
    icon: TodoIcon,
    component: TodoExtensionView,
  },
  {
    slotId: 'mcp',
    label: 'MCP 工具',
    matchInterface: 'mcp@1',
    icon: McpIcon,
    component: McpExtensionView,
  },
  {
    slotId: 'memory',
    label: '记忆库',
    matchInterface: 'memory@1',
    icon: MemoryIcon,
    component: MemoryExtensionView,
  },
  {
    slotId: 'scheduler',
    label: '定时任务',
    matchInterface: 'scheduler@1',
    icon: SchedulerIcon,
    component: SchedulerExtensionView,
  },
  {
    slotId: 'embodied',
    label: '具身',
    matchInterface: 'embodied@1',
    icon: EmbodiedIcon,
    component: EmbodiedExtensionView,
  },
];

export function matchesInterfacePrefix(iface: string | null | undefined, prefix: string): boolean {
  if (!iface) return false;
  return iface === prefix || iface.startsWith(`${prefix}.`);
}

export function extensionMatchesSlot(
  ext: ExtensionItem,
  services: ControlServiceItem[],
  spec: ExtensionSlotSpec,
): boolean {
  if (ext.provides.some((p) => matchesInterfacePrefix(p, spec.matchInterface))) {
    return true;
  }
  const ownedServices = services.filter((svc) => ext.controlNamespaces.includes(svc.namespace));
  return ownedServices.some((svc) => matchesInterfacePrefix(svc.interface, spec.matchInterface));
}

export function resolveSlotForExtension(
  ext: ExtensionItem,
  services: ControlServiceItem[],
): ExtensionSlotSpec | null {
  return EXTENSION_L1_REGISTRY.find((spec) => extensionMatchesSlot(ext, services, spec)) ?? null;
}

export function resolveExtensionSlotMeta(slotId: string): ExtensionSlotSpec | undefined {
  return EXTENSION_L1_REGISTRY.find((spec) => spec.slotId === slotId);
}

/**
 * Identifies Homie's own local opt-in `oms-ext-workspace` sidecar registration so the Extensions
 * Center can represent it cleanly via the top Local Workspace banner without duplicating a card.
 */
export function isLocalHomieWorkspaceExtension(
  ext: ExtensionItem,
  localExtensionId: string | null | undefined,
): boolean {
  if (localExtensionId && ext.id === localExtensionId) {
    return true;
  }
  return ext.management === 'external' && ext.id.startsWith('ws-homie-');
}

/**
 * Returns the extension's own self-declared display name (`extension.toml` `[extension].name`
 * or handshake `name`), falling back only to its mount `id`.
 */
export function resolveExtensionName(ext: ExtensionItem): string {
  const name = ext.name.trim();
  return name.length > 0 ? name : ext.id;
}

/**
 * Returns the extension's own self-declared summary (`extension.toml` `[extension].description`
 * or handshake `description`, falling back to its own `ControlServiceSpec.description`).
 * Returns `null` when the extension declared neither — never fabricates UI wrapper copy.
 */
export function resolveExtensionDescription(
  ext: ExtensionItem,
  services: ControlServiceItem[],
): string | null {
  const direct = ext.description?.trim();
  if (direct) return direct;
  const svcDesc = services.find((svc) => svc.description.trim().length > 0)?.description.trim();
  return svcDesc || null;
}

export interface LiveExtensionNavItem {
  slotId: string;
  label: string;
  icon: ComponentType<{ className?: string }>;
  health: ExtensionHealth;
}

/**
 * Computes the dynamic sidebar shortcuts under「能力」strictly from currently installed/online
 * extensions on `oms` (plus Homie's local workspace sidecar when enabled).
 */
export function resolveLiveExtensionNavItems(
  snapshot: ExtensionsSnapshot,
  workspace: LocalWorkspaceState,
): LiveExtensionNavItem[] {
  const items: LiveExtensionNavItem[] = [];
  for (const spec of EXTENSION_L1_REGISTRY) {
    const matchedExts = snapshot.extensions.filter((ext) =>
      extensionMatchesSlot(ext, snapshot.controlServices, spec),
    );
    const matchedServices = snapshot.controlServices.filter((svc) =>
      matchesInterfacePrefix(svc.interface, spec.matchInterface),
    );
    const isLocalWorkspaceActive = spec.slotId === 'workspace' && workspace.enabled;
    if (matchedExts.length === 0 && matchedServices.length === 0 && !isLocalWorkspaceActive) {
      continue;
    }

    const health: ExtensionHealth = matchedExts.some((e) => e.health === 'running')
      ? 'running'
      : matchedExts.some((e) => e.health === 'failed') ||
          (spec.slotId === 'workspace' && workspace.status === 'error')
        ? 'failed'
        : matchedServices.length > 0 ||
            (spec.slotId === 'workspace' && workspace.status === 'running')
          ? 'running'
          : (matchedExts[0]?.health ?? 'stopped');

    items.push({
      slotId: spec.slotId,
      label: spec.label,
      icon: spec.icon,
      health,
    });
  }
  return items;
}
