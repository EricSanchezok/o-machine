import { type ComponentType, lazy } from 'react';
import type {
  ControlServiceItem,
  ExtensionHealth,
  ExtensionItem,
  ExtensionsSnapshot,
  LocalWorkspaceState,
} from '@/bridge/generated';
import { FolderIcon, McpIcon, MemoryIcon, SchedulerIcon, TodoIcon } from '@/design/icons';

export interface ExtensionViewProps {
  slotId: string;
  label: string;
  description: string;
  extension: ExtensionItem | null;
  services: ControlServiceItem[];
}

export interface ExtensionSlotSpec {
  slotId: string;
  label: string;
  description: string;
  /** Versioned InterfaceContract prefix matched against `ControlServiceItem.interface` or `ExtensionItem.provides`. */
  matchInterface: string;
  icon: ComponentType<{ className?: string }>;
  component: ComponentType<ExtensionViewProps>;
}

const WorkspaceExtensionView = lazy(
  () => import('@/features/extensions/views/WorkspaceExtensionView'),
);
const TodoExtensionView = lazy(() => import('@/features/extensions/views/TodoExtensionView'));
const ExtensionSlotView = lazy(() => import('@/features/extensions/views/ExtensionSlotView'));

/**
 * Pluggable L1 Interface-Contract View Registry.
 *
 * Dispatches strictly by versioned O-Machine `InterfaceContract` family (`workspace@1`, `todo@1`,
 * `mcp@1`, `memory@1`, `scheduler@1`) so both first-party and third-party implementations receive
 * dedicated views automatically without hardcoding extension mount IDs.
 */
export const EXTENSION_L1_REGISTRY: readonly ExtensionSlotSpec[] = [
  {
    slotId: 'workspace',
    label: '工作区',
    description: '管理本机与云端挂载的工作目录及后台进程',
    matchInterface: 'workspace@1',
    icon: FolderIcon,
    component: WorkspaceExtensionView,
  },
  {
    slotId: 'todo',
    label: '待办清单',
    description: '查看分身正在推进的任务清单与历史归档',
    matchInterface: 'todo@1',
    icon: TodoIcon,
    component: TodoExtensionView,
  },
  {
    slotId: 'mcp',
    label: 'MCP 工具',
    description: '管理已接入的 MCP 服务与外部工具能力',
    matchInterface: 'mcp@1',
    icon: McpIcon,
    component: ExtensionSlotView,
  },
  {
    slotId: 'memory',
    label: '记忆库',
    description: '浏览、检索与管理长期记忆条目',
    matchInterface: 'memory@1',
    icon: MemoryIcon,
    component: ExtensionSlotView,
  },
  {
    slotId: 'scheduler',
    label: '定时任务',
    description: '查看周期计划、倒计时与执行记录',
    matchInterface: 'scheduler@1',
    icon: SchedulerIcon,
    component: ExtensionSlotView,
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
 * Normalizes ugly auto-generated KERI AID suffixes (e.g. `Homie Workspace (om1_6gaern...)`) into
 * clean human-readable display names while preserving the raw ID for tooltips and developer views.
 */
export function formatFriendlyExtensionName(ext: ExtensionItem): string {
  const cleaned = ext.name.replace(/\s*\(om1_[a-zA-Z0-9]+\)\s*$/u, '').trim();
  if (cleaned === 'Homie Workspace') return '本机工作区节点';
  if (cleaned === 'Workspace Executor' || cleaned === 'Workspace Sandbox') return '云端工作区';
  if (cleaned === 'Bot Todo List') return '分身待办清单';
  return cleaned || ext.id;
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
      : matchedExts.some((e) => e.health === 'failed')
        ? 'failed'
        : matchedServices.length > 0 || workspace.status === 'running'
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
