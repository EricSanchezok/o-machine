/**
 * Curated Soft-Solid (`iOS / Things 3` tonal solid) icon barrel for `apps/homie/web`.
 *
 * - The 4 signature top-bar navigation glyphs (`ChatIcon`, `BotsIcon`, `CapabilitiesIcon`,
 *   `PreferencesIcon`) are precision-crafted opacity-layered solid forms with zero wireframe
 *   strokes, zero robot heads, and zero 4-point AI sparkles.
 * - Secondary action icons inherit `weight="fill"` from `@phosphor-icons/react` via
 *   `<IconContext.Provider>` in `PanelSurface`.
 */

import {
  ArrowLeft as PhosphorArrowLeft,
  ArrowSquareOut as PhosphorArrowSquareOut,
  Check as PhosphorCheck,
  ClockCounterClockwise as PhosphorClockCounterClockwise,
  Command as PhosphorCommand,
  DownloadSimple as PhosphorDownloadSimple,
  type Icon as PhosphorIcon,
  type IconProps as PhosphorIconProps,
  LinkBreak as PhosphorLinkBreak,
  LinkSimple as PhosphorLinkSimple,
  Minus as PhosphorMinus,
  Plus as PhosphorPlus,
  Pulse as PhosphorPulse,
  X as PhosphorX,
} from '@phosphor-icons/react';
import type { SVGProps } from 'react';

type GlyphProps = SVGProps<SVGSVGElement>;

/**
 * Phosphor renders certain pure-symbol glyphs (`Check`, `Command`, `Plus`, `X`, `LinkSimple`,
 * `Pulse`) inside an opaque filled square box whenever `weight="fill"` is inherited from context.
 * Locking them to crisp `bold` stroke weight keeps every symbol clean across the entire app.
 */
function withStrokeWeight(Icon: PhosphorIcon, defaultWeight: PhosphorIconProps['weight'] = 'bold') {
  return function StrokeGlyph({ weight = defaultWeight, ...props }: PhosphorIconProps) {
    return <Icon weight={weight} {...props} />;
  };
}

export const ArrowLeftIcon = withStrokeWeight(PhosphorArrowLeft, 'bold');
export const CheckIcon = withStrokeWeight(PhosphorCheck, 'bold');
export const CommandKeyIcon = withStrokeWeight(PhosphorCommand, 'bold');
export const PlusIcon = withStrokeWeight(PhosphorPlus, 'bold');
export const MinusIcon = withStrokeWeight(PhosphorMinus, 'bold');
export const CloseIcon = withStrokeWeight(PhosphorX, 'bold');
export const PairIcon = withStrokeWeight(PhosphorLinkSimple, 'bold');
export const UnlinkIcon = withStrokeWeight(PhosphorLinkBreak, 'bold');
export const PulseIcon = withStrokeWeight(PhosphorPulse, 'bold');
export const ExportIcon = withStrokeWeight(PhosphorDownloadSimple, 'bold');
export const HistoryClockIcon = withStrokeWeight(PhosphorClockCounterClockwise, 'bold');
export const ExternalLinkIcon = withStrokeWeight(PhosphorArrowSquareOut, 'bold');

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
  ArrowCounterClockwise as ResetIcon,
  ArrowDown as ArrowDownIcon,
  ArrowLineRight as DockEdgeIcon,
  ArrowRight as ArrowRightIcon,
  ArrowsOutSimple as ExpandDetailIcon,
  ArrowUp as ArrowUpIcon,
  BellSlash as DndIcon,
  BookOpenText as ProfileDocIcon,
  Broadcast as SignalIcon,
  CalendarDots as CalendarIcon,
  Camera as CameraIcon,
  CaretDown as CaretDownIcon,
  CaretRight as CaretRightIcon,
  CaretUp as CaretUpIcon,
  CaretUpDown as SortIcon,
  ChartBar as OverviewIcon,
  CheckCircle as CheckCircleIcon,
  CircleHalf as AppearanceIcon,
  Clock as SchedulerIcon,
  Compass as DiscoverIcon,
  Copy as CopyIcon,
  Cpu as ModelsIcon,
  Cube as EmbodiedIcon,
  Database as MemoryIcon,
  DotsThree as MoreIcon,
  Eye as EyeIcon,
  File as FileIcon,
  FileArchive as FileArchiveIcon,
  FileAudio as FileAudioIcon,
  FileCode as FileCodeIcon,
  FileCsv as FileCsvIcon,
  FileDoc as FileDocIcon,
  FileImage as FileImageIcon,
  FileMd as FileMdIcon,
  FilePdf as FilePdfIcon,
  FilePpt as FilePptIcon,
  FileTxt as FileTxtIcon,
  FileVideo as FileVideoIcon,
  FileXls as FileXlsIcon,
  Folder as FolderIcon,
  FolderOpen as FolderOpenIcon,
  Graph as GraphNetworkIcon,
  HandPalm as HandStopIcon,
  HardDrives as ServerIcon,
  Heartbeat as HeartbeatIcon,
  IconContext,
  Key as KeyIcon,
  Keyboard as ShortcutIcon,
  Lightning as UrgentIcon,
  ListChecks as TodoIcon,
  LockSimple as LockIcon,
  LockSimpleOpen as LockOpenIcon,
  MagnifyingGlass as SearchIcon,
  MagnifyingGlassMinus as ZoomOutIcon,
  MagnifyingGlassPlus as ZoomInIcon,
  Monitor as SystemThemeIcon,
  Moon as DarkThemeIcon,
  MoonStars as DreamIcon,
  Palette as SkinIcon,
  PaperPlaneTilt as SendBotIcon,
  Pause as PauseIcon,
  PencilSimple as EditIcon,
  Play as PlayIcon,
  Plug as DirectConnectIcon,
  PlugsConnected as McpIcon,
  Power as AutostartIcon,
  PushPin as PinIcon,
  QrCode as QrCodeIcon,
  ShieldCheck as AclShieldIcon,
  SidebarSimple as SidebarToggleIcon,
  SlidersHorizontal as ConfigIcon,
  Smiley as CompanionIcon,
  Stop as StopIcon,
  Sun as LightThemeIcon,
  Tag as EntityTagIcon,
  TerminalWindow as RpcIcon,
  Trash as TrashIcon,
  WarningCircle as WarningIcon,
  Wrench as ToolIcon,
} from '@phosphor-icons/react';
