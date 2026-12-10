import { motion } from 'motion/react';
import { type KeyboardEvent, lazy, Suspense, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import type { ThemeMode } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import {
  AppearanceIcon,
  AutostartIcon,
  CompanionIcon,
  CopyIcon,
  DarkThemeIcon,
  DndIcon,
  LightThemeIcon,
  PinIcon,
  ShortcutIcon,
  SkinIcon,
  SystemThemeIcon,
} from '@/design/icons';
import { SPRING_SNAPPY } from '@/design/motion';
import { IconButton, ScrollArea, SurfaceRow, Switch } from '@/design/primitives';
import { HOMIE_SKINS, resolveSkinId } from '@/design/skins';

const AvatarSkinPicker = lazy(() => import('@/avatar/boopface/AvatarSkinPicker'));

const THEME_MODES: readonly {
  id: ThemeMode;
  label: string;
  icon: typeof SystemThemeIcon;
}[] = [
  { id: 'system', label: '跟随系统', icon: SystemThemeIcon },
  { id: 'light', label: '浅色', icon: LightThemeIcon },
  { id: 'dark', label: '深色', icon: DarkThemeIcon },
];

function formatRecordedShortcut(ev: KeyboardEvent<HTMLButtonElement>): string | null {
  if (ev.key === 'Escape') return null;
  if (['Meta', 'Control', 'Alt', 'Shift'].includes(ev.key)) return null;

  const parts: string[] = [];
  if (ev.metaKey || ev.ctrlKey) parts.push('CmdOrCtrl');
  if (ev.altKey) parts.push('Alt');
  if (ev.shiftKey) parts.push('Shift');
  if (parts.length === 0) return null;

  const key = ev.key === ' ' ? 'Space' : ev.key.length === 1 ? ev.key.toUpperCase() : ev.key;
  parts.push(key);
  return parts.join('+');
}

export function SettingsView() {
  const settings = useHomieStore((s) => s.settings);
  const patchSettings = useHomieStore((s) => s.patchSettings);
  const { preferences } = settings;
  const activePanelSkin = resolveSkinId(preferences.panelSkin);

  const [recordingShortcut, setRecordingShortcut] = useState(false);

  async function applyPatch(patch: Parameters<typeof patchSettings>[0]) {
    try {
      await patchSettings(patch);
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  function handleShortcutKeyDown(ev: KeyboardEvent<HTMLButtonElement>) {
    if (!recordingShortcut) return;
    ev.preventDefault();
    ev.stopPropagation();
    if (ev.key === 'Escape') {
      setRecordingShortcut(false);
      return;
    }
    const recorded = formatRecordedShortcut(ev);
    if (!recorded) return;
    setRecordingShortcut(false);
    void applyPatch({ wakeShortcut: recorded }).then(() => {
      toast.success(`已绑定 ${recorded}`);
    });
  }

  async function handleCopyDataDir() {
    try {
      await navigator.clipboard.writeText(settings.dataDir);
      toast.success('已复制路径');
    } catch {
      toast(settings.dataDir);
    }
  }

  return (
    <ScrollArea feathered className="h-full" viewportClassName="px-5 pt-4 pb-6 space-y-2.5">
      {/* Appearance (System / Light / Dark) */}
      <SurfaceRow className="flex items-center justify-between gap-3">
        <div className="flex items-center gap-3">
          <AppearanceIcon className="h-4 w-4 text-secondary" />
          <span className="text-sm font-medium text-primary">外观</span>
        </div>
        <div className="flex items-center gap-0.5 rounded-pill bg-wash p-0.5">
          {THEME_MODES.map((opt) => {
            const Icon = opt.icon;
            const active = preferences.theme === opt.id;
            return (
              <motion.button
                key={opt.id}
                type="button"
                aria-label={opt.label}
                title={opt.label}
                whileTap={{ scale: 0.92 }}
                transition={SPRING_SNAPPY}
                onClick={() => void applyPatch({ theme: opt.id })}
                className={cn(
                  'flex h-7 w-8 cursor-pointer items-center justify-center rounded-pill transition-colors outline-none focus:outline-none',
                  active
                    ? 'bg-floating text-primary shadow-float'
                    : 'text-muted hover:text-primary',
                )}
              >
                <Icon className="h-3.5 w-3.5" />
              </motion.button>
            );
          })}
        </div>
      </SurfaceRow>

      {/* Extensible Skin Selector (Warm Ivory / Clear Glass / future skins) */}
      <SurfaceRow className="flex items-center justify-between gap-3">
        <div className="flex items-center gap-3">
          <SkinIcon className="h-4 w-4 text-secondary" />
          <span className="text-sm font-medium text-primary">皮肤</span>
        </div>
        <div className="flex items-center gap-1.5">
          {HOMIE_SKINS.map((entry) => {
            const active = activePanelSkin === entry.id;
            return (
              <motion.button
                key={entry.id}
                type="button"
                whileTap={{ scale: 0.94 }}
                transition={SPRING_SNAPPY}
                onClick={() => void applyPatch({ panelSkin: entry.id })}
                className={cn(
                  'inline-flex cursor-pointer items-center gap-1.5 rounded-pill px-3 py-1 text-xs font-medium transition-colors outline-none focus:outline-none',
                  active
                    ? 'bg-floating text-primary shadow-float'
                    : 'bg-wash text-muted hover:text-primary',
                )}
              >
                <span className={cn('h-2.5 w-2.5 rounded-pill', entry.swatchClass)} />
                <span>{entry.label}</span>
              </motion.button>
            );
          })}
        </div>
      </SurfaceRow>

      {/* Companion 3D Skin (188 BoopFace Pointer-Lit Materials) & Roundness */}
      <SurfaceRow className="flex items-center justify-between gap-3">
        <div className="flex items-center gap-3">
          <CompanionIcon className="h-4 w-4 text-secondary" />
          <span className="text-sm font-medium text-primary">桌宠</span>
        </div>
        <Suspense
          fallback={<span className="inline-flex h-7 w-24 rounded-pill bg-wash" aria-hidden />}
        >
          <AvatarSkinPicker
            panelSkin={activePanelSkin}
            avatarSkin={preferences.avatarSkin}
            avatarRoundness={preferences.avatarRoundness}
            onChangeSkin={(avatarSkin) => void applyPatch({ avatarSkin })}
            onChangeRoundness={(avatarRoundness) => void applyPatch({ avatarRoundness })}
          />
        </Suspense>
      </SurfaceRow>

      {/* Do Not Disturb */}
      <SurfaceRow className="flex items-center justify-between gap-3">
        <div className="flex items-center gap-3">
          <DndIcon className="h-4 w-4 text-secondary" />
          <span className="text-sm font-medium text-primary">勿扰</span>
        </div>
        <Switch
          label="勿扰"
          checked={preferences.dnd}
          onCheckedChange={(dnd) => void applyPatch({ dnd })}
        />
      </SurfaceRow>

      {/* Pet Always on Top */}
      <SurfaceRow className="flex items-center justify-between gap-3">
        <div className="flex items-center gap-3">
          <PinIcon className="h-4 w-4 text-secondary" />
          <span className="text-sm font-medium text-primary">桌宠置顶</span>
        </div>
        <Switch
          label="桌宠置顶"
          checked={preferences.petAlwaysOnTop}
          onCheckedChange={(petAlwaysOnTop) => void applyPatch({ petAlwaysOnTop })}
        />
      </SurfaceRow>

      {/* Launch at Login */}
      <SurfaceRow className="flex items-center justify-between gap-3">
        <div className="flex items-center gap-3">
          <AutostartIcon className="h-4 w-4 text-secondary" />
          <span className="text-sm font-medium text-primary">开机启动</span>
        </div>
        <Switch
          label="开机启动"
          checked={preferences.launchAtLogin}
          onCheckedChange={(launchAtLogin) => void applyPatch({ launchAtLogin })}
        />
      </SurfaceRow>

      {/* Interactive Global Wake Shortcut Recorder */}
      <SurfaceRow className="flex items-center justify-between gap-3">
        <div className="flex items-center gap-3">
          <ShortcutIcon className="h-4 w-4 text-secondary" />
          <span className="text-sm font-medium text-primary">唤醒键</span>
        </div>
        <motion.button
          type="button"
          data-recording-shortcut={recordingShortcut ? 'true' : undefined}
          whileTap={{ scale: 0.95 }}
          transition={SPRING_SNAPPY}
          onClick={() => setRecordingShortcut((v) => !v)}
          onBlur={() => setRecordingShortcut(false)}
          onKeyDown={handleShortcutKeyDown}
          className={cn(
            'cursor-pointer rounded-pill px-3 py-1 font-mono text-xs transition-colors outline-none',
            recordingShortcut
              ? 'bg-accent text-accent-fg shadow-glow'
              : 'bg-floating text-primary shadow-float',
          )}
        >
          {recordingShortcut ? '按下组合键…' : preferences.wakeShortcut}
        </motion.button>
      </SurfaceRow>

      {/* Discreet dataDir copy icon (zero visual noise) */}
      <div className="flex justify-end pt-2">
        <IconButton
          label={settings.dataDir}
          tooltipSide="left"
          onClick={() => void handleCopyDataDir()}
        >
          <CopyIcon className="h-3.5 w-3.5" />
        </IconButton>
      </div>
    </ScrollArea>
  );
}
