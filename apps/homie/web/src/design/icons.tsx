/**
 * Curated Soft-Solid (`iOS / Things 3` tonal solid) icon barrel for `apps/homie/web`.
 *
 * - The 4 signature top-bar navigation glyphs (`ChatIcon`, `BotsIcon`, `CapabilitiesIcon`,
 *   `PreferencesIcon`) are precision-crafted opacity-layered solid forms with zero wireframe
 *   strokes, zero robot heads, and zero 4-point AI sparkles.
 * - Secondary action icons inherit `weight="fill"` from `@phosphor-icons/react` via
 *   `<IconContext.Provider>` in `PanelSurface`.
 */

import type { SVGProps } from 'react';

type GlyphProps = SVGProps<SVGSVGElement>;

/** Soft-solid rounded speech pill (Chat). */
export function ChatIcon({ className, ...props }: GlyphProps) {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="currentColor"
      aria-hidden="true"
      className={className}
      {...props}
    >
      <rect x="3.5" y="4.5" width="17" height="12.5" rx="5.5" />
      <path d="M8.5 16.5v3.2c0 .6.7.9 1.15.5l4-3.7H8.5Z" />
    </svg>
  );
}

/** Soft-solid primary core + orbiting companion spheres (Bots / parallel workers). */
export function BotsIcon({ className, ...props }: GlyphProps) {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="currentColor"
      aria-hidden="true"
      className={className}
      {...props}
    >
      <circle cx="12" cy="12" r="4.2" />
      <circle cx="18.2" cy="6.4" r="2.3" opacity="0.65" />
      <circle cx="6.2" cy="17.8" r="2" opacity="0.45" />
    </svg>
  );
}

/** Soft-solid 2x2 rounded circular dot matrix with diagonal tonal depth (Capabilities). */
export function CapabilitiesIcon({ className, ...props }: GlyphProps) {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="currentColor"
      aria-hidden="true"
      className={className}
      {...props}
    >
      <circle cx="7.5" cy="7.5" r="3.1" />
      <circle cx="16.5" cy="7.5" r="3.1" opacity="0.6" />
      <circle cx="7.5" cy="16.5" r="3.1" opacity="0.6" />
      <circle cx="16.5" cy="16.5" r="3.1" />
    </svg>
  );
}

/** Soft-solid pill tracks with solid tactile knobs (Preferences). */
export function PreferencesIcon({ className, ...props }: GlyphProps) {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="currentColor"
      aria-hidden="true"
      className={className}
      {...props}
    >
      <rect x="4" y="6.8" width="16" height="2.4" rx="1.2" opacity="0.38" />
      <circle cx="9.5" cy="8" r="3" />
      <rect x="4" y="14.8" width="16" height="2.4" rx="1.2" opacity="0.38" />
      <circle cx="15" cy="16" r="3" />
    </svg>
  );
}

export {
  AppWindow as PanelExpandIcon,
  Archive as ArchiveIcon,
  ArrowBendUpLeft as ReplyIcon,
  ArrowClockwise as RefreshIcon,
  ArrowDown as ArrowDownIcon,
  ArrowLineRight as DockEdgeIcon,
  ArrowRight as ArrowRightIcon,
  ArrowsOutSimple as ExpandDetailIcon,
  ArrowUp as ArrowUpIcon,
  BellSlash as DndIcon,
  Broadcast as SignalIcon,
  CaretDown as CaretDownIcon,
  CaretRight as CaretRightIcon,
  CaretUpDown as SortIcon,
  ChartBar as OverviewIcon,
  Check as CheckIcon,
  CheckCircle as CheckCircleIcon,
  CircleHalf as AppearanceIcon,
  Clock as SchedulerIcon,
  Command as CommandKeyIcon,
  Compass as DiscoverIcon,
  Copy as CopyIcon,
  Cpu as ModelsIcon,
  Database as MemoryIcon,
  DotsThree as MoreIcon,
  File as FileIcon,
  Folder as FolderIcon,
  FolderOpen as FolderOpenIcon,
  GitBranch as RouteIcon,
  HardDrives as ServerIcon,
  IconContext,
  Key as KeyIcon,
  Keyboard as ShortcutIcon,
  Lightning as UrgentIcon,
  LinkSimple as PairIcon,
  ListChecks as TodoIcon,
  MagnifyingGlass as SearchIcon,
  Monitor as SystemThemeIcon,
  Moon as DarkThemeIcon,
  Palette as SkinIcon,
  PaperPlaneTilt as SendBotIcon,
  Play as PlayIcon,
  Plug as DirectConnectIcon,
  PlugsConnected as McpIcon,
  Plus as PlusIcon,
  Power as AutostartIcon,
  Pulse as PulseIcon,
  PushPin as PinIcon,
  SidebarSimple as SidebarToggleIcon,
  SlidersHorizontal as ConfigIcon,
  Smiley as CompanionIcon,
  Stop as StopIcon,
  Sun as LightThemeIcon,
  TerminalWindow as RpcIcon,
  Trash as TrashIcon,
  X as CloseIcon,
} from '@phosphor-icons/react';
