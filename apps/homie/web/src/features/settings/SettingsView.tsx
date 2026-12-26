import { motion } from 'motion/react';
import { type KeyboardEvent, lazy, Suspense, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import type { ThemeMode } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { copyToClipboard } from '@/design/clipboard';
import { cn } from '@/design/cn';
import {
  AppearanceIcon,
  AutostartIcon,
  CompanionIcon,
  CopyIcon,
  DarkThemeIcon,
  DndIcon,
  ExportIcon,
  FolderIcon,
  FolderOpenIcon,
  LightThemeIcon,
  PinIcon,
  ShortcutIcon,
  SkinIcon,
  SystemThemeIcon,
} from '@/design/icons';
import { SPRING_SNAPPY } from '@/design/motion';
import {
  Button,
  Disclosure,
  IconButton,
  ScrollArea,
  SectionGroup,
  SettingRow,
  Switch,
} from '@/design/primitives';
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

function resolveShortcutKeyFromCode(code: string, fallbackKey: string): string | null {
  if (code === 'Space') return 'Space';
  if (/^Key[A-Z]$/.test(code)) return code.slice(3);
  if (/^Digit[0-9]$/.test(code)) return code.slice(5);
  if (/^F(?:[1-9]|1[0-9]|2[0-4])$/.test(code)) return code;
  const codeMap: Record<string, string> = {
    ArrowUp: 'Up',
    ArrowDown: 'Down',
    ArrowLeft: 'Left',
    ArrowRight: 'Right',
    Enter: 'Enter',
    Tab: 'Tab',
    Backspace: 'Backspace',
    Delete: 'Delete',
    Home: 'Home',
    End: 'End',
    PageUp: 'PageUp',
    PageDown: 'PageDown',
    Backquote: '`',
    Minus: '-',
    Equal: '=',
    BracketLeft: '[',
    BracketRight: ']',
    Backslash: '\\',
    Semicolon: ';',
    Quote: "'",
    Comma: ',',
    Period: '.',
    Slash: '/',
  };
  if (code in codeMap) return codeMap[code] ?? null;
  if (fallbackKey === ' ' || fallbackKey === '\u00a0') return 'Space';
  if (fallbackKey.length === 1 && /^[\x21-\x7e]$/.test(fallbackKey)) {
    return fallbackKey.toUpperCase();
  }
  return null;
}

function formatRecordedShortcut(ev: KeyboardEvent<HTMLButtonElement>): string | null {
  if (ev.key === 'Escape' || ev.code === 'Escape') return null;
  if (
    ['Meta', 'Control', 'Alt', 'Shift'].includes(ev.key) ||
    /^(?:Meta|Control|Alt|Shift)(?:Left|Right)$/.test(ev.code)
  ) {
    return null;
  }

  const parts: string[] = [];
  if (ev.metaKey || ev.ctrlKey) parts.push('CmdOrCtrl');
  if (ev.altKey) parts.push('Alt');
  if (ev.shiftKey) parts.push('Shift');
  if (parts.length === 0) return null;

  const key = resolveShortcutKeyFromCode(ev.code, ev.key);
  if (!key) return null;
  parts.push(key);
  return parts.join('+');
}

export function SettingsView() {
  const settings = useHomieStore((s) => s.settings);
  const patchSettings = useHomieStore((s) => s.patchSettings);
  const { preferences } = settings;
  const activePanelSkin = resolveSkinId(preferences.panelSkin);

  const [recordingShortcut, setRecordingShortcut] = useState(false);

  async function applyPatch(patch: Parameters<typeof patchSettings>[0]): Promise<boolean> {
    try {
      await patchSettings(patch);
      return true;
    } catch (err) {
      toast.error(formatBridgeError(err));
      return false;
    }
  }

  function handleShortcutKeyDown(ev: KeyboardEvent<HTMLButtonElement>) {
    if (!recordingShortcut) return;
    ev.preventDefault();
    ev.stopPropagation();
    if (ev.key === 'Escape' || ev.code === 'Escape') {
      setRecordingShortcut(false);
      return;
    }
    const recorded = formatRecordedShortcut(ev);
    if (!recorded) return;
    setRecordingShortcut(false);
    void applyPatch({ wakeShortcut: recorded }).then((ok) => {
      if (ok) {
        toast.success(`已绑定 ${recorded}`);
      }
    });
  }

  async function handlePickDownloadDir() {
    try {
      const selected = await homieBridge.pickDirectory({
        title: '选择附件下载目录',
        defaultPath: settings.resolvedDownloadDir,
      });
      if (!selected) return;
      await patchSettings({ downloadDir: selected });
      toast.success('已更新附件下载目录');
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function handleResetDownloadDir() {
    try {
      await patchSettings({ downloadDir: '' });
      toast.success('已恢复默认下载目录');
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function handleOpenDownloadDir() {
    try {
      await homieBridge.revealPath(settings.resolvedDownloadDir);
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  async function handleOpenLogsDir() {
    try {
      await homieBridge.revealPath(settings.logsDir);
    } catch (err) {
      toast.error(formatBridgeError(err));
    }
  }

  return (
    <ScrollArea className="h-full" viewportClassName="px-6 py-5">
      <div className="mx-auto max-w-2xl space-y-6 pb-4">
        <SectionGroup title="外观与桌宠" description="实时同步主面板与桌宠视觉风格">
          <SettingRow
            icon={<AppearanceIcon className="h-4 w-4" />}
            label="色彩模式"
            description="跟随系统或固定浅色 / 深色"
          >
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
                      'flex h-7 w-8 cursor-pointer items-center justify-center rounded-pill transition-all outline-none focus:outline-none',
                      active ? 'homie-tactile text-primary' : 'text-muted hover:text-primary',
                    )}
                  >
                    <Icon className="h-3.5 w-3.5" />
                  </motion.button>
                );
              })}
            </div>
          </SettingRow>

          <SettingRow
            icon={<SkinIcon className="h-4 w-4" />}
            label="面板皮肤"
            description="统一控制面板材质、强调色与图表色板"
          >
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
                      'inline-flex cursor-pointer items-center gap-1.5 rounded-pill px-3 py-1 text-xs font-medium transition-all outline-none focus:outline-none',
                      active
                        ? 'homie-tactile text-primary'
                        : 'bg-wash text-muted hover:text-primary',
                    )}
                  >
                    <span className={cn('h-2.5 w-2.5 rounded-pill', entry.swatchClass)} />
                    <span>{entry.label}</span>
                  </motion.button>
                );
              })}
            </div>
          </SettingRow>

          <SettingRow
            icon={<CompanionIcon className="h-4 w-4" />}
            label="桌宠造型"
            description="选择桌面伙伴的材质和外观"
          >
            <Suspense
              fallback={<span className="inline-flex h-7 w-28 rounded-pill bg-wash" aria-hidden />}
            >
              <AvatarSkinPicker
                panelSkin={activePanelSkin}
                avatarSkin={preferences.avatarSkin}
                avatarRoundness={preferences.avatarRoundness}
                avatarSize={preferences.avatarSize}
                onChangeSkin={(avatarSkin) => void applyPatch({ avatarSkin })}
                onChangeRoundness={(avatarRoundness) => void applyPatch({ avatarRoundness })}
                onChangeSize={(avatarSize) => void applyPatch({ avatarSize })}
              />
            </Suspense>
          </SettingRow>
        </SectionGroup>

        <SectionGroup title="陪伴与提醒" description="控制桌宠悬浮层级与消息打扰方式">
          <SettingRow
            icon={<DndIcon className="h-4 w-4" />}
            label="勿扰休眠"
            description="闭眼休息并静默后台通知，主动在桌宠发消息时自动唤醒"
          >
            <Switch
              label="勿扰"
              checked={preferences.dnd}
              onCheckedChange={(dnd) => void applyPatch({ dnd })}
            />
          </SettingRow>

          <SettingRow
            icon={<PinIcon className="h-4 w-4" />}
            label="桌宠置顶"
            description="始终悬浮于其他桌面应用之上"
          >
            <Switch
              label="桌宠置顶"
              checked={preferences.petAlwaysOnTop}
              onCheckedChange={(petAlwaysOnTop) => void applyPatch({ petAlwaysOnTop })}
            />
          </SettingRow>
        </SectionGroup>

        <SectionGroup title="系统与快捷键">
          <SettingRow
            icon={<ShortcutIcon className="h-4 w-4" />}
            label="全局唤醒键"
            description="随时在桌宠下方唤起快捷输入框"
          >
            <motion.button
              type="button"
              data-recording-shortcut={recordingShortcut ? 'true' : undefined}
              whileTap={{ scale: 0.95 }}
              transition={SPRING_SNAPPY}
              onClick={() => setRecordingShortcut((v) => !v)}
              onBlur={() => setRecordingShortcut(false)}
              onKeyDown={handleShortcutKeyDown}
              className={cn(
                'cursor-pointer rounded-pill px-3 py-1 font-mono text-xs transition-all outline-none',
                recordingShortcut
                  ? 'homie-tactile-accent text-accent-fg'
                  : 'homie-tactile text-primary',
              )}
            >
              {recordingShortcut ? '按下组合键…' : preferences.wakeShortcut}
            </motion.button>
          </SettingRow>

          <SettingRow
            icon={<AutostartIcon className="h-4 w-4" />}
            label="开机启动"
            description="登录系统后自动启动 Homie 桌宠"
          >
            <Switch
              label="开机启动"
              checked={preferences.launchAtLogin}
              onCheckedChange={(launchAtLogin) => void applyPatch({ launchAtLogin })}
            />
          </SettingRow>
        </SectionGroup>

        <SectionGroup title="本地存储">
          <SettingRow
            icon={<ExportIcon className="h-4 w-4" />}
            label="附件下载目录"
            description={settings.resolvedDownloadDir}
          >
            <div className="flex shrink-0 items-center gap-1.5">
              {preferences.downloadDir ? (
                <Button size="sm" variant="ghost" onClick={() => void handleResetDownloadDir()}>
                  恢复默认
                </Button>
              ) : null}
              <Button size="sm" variant="soft" onClick={() => void handlePickDownloadDir()}>
                更改目录
              </Button>
              <IconButton
                label="打开目录"
                tooltipSide="top"
                onClick={() => void handleOpenDownloadDir()}
                className="h-7 w-7"
              >
                <FolderOpenIcon className="h-3.5 w-3.5" />
              </IconButton>
            </div>
          </SettingRow>
        </SectionGroup>
        <Disclosure title="本地数据与诊断">
          <SectionGroup>
            <SettingRow
              icon={<FolderOpenIcon className="h-4 w-4" />}
              label="运行日志目录"
              description={settings.logsDir}
            >
              <Button size="sm" variant="soft" onClick={() => void handleOpenLogsDir()}>
                <FolderOpenIcon className="h-3.5 w-3.5" />
                <span>打开目录</span>
              </Button>
            </SettingRow>

            <SettingRow
              icon={<FolderIcon className="h-4 w-4" />}
              label="配置与令牌目录"
              description={settings.dataDir}
            >
              <Button
                size="sm"
                variant="soft"
                onClick={() => void copyToClipboard(settings.dataDir, '已复制本地数据目录')}
              >
                <CopyIcon className="h-3.5 w-3.5" />
                <span>复制路径</span>
              </Button>
            </SettingRow>
          </SectionGroup>
        </Disclosure>
      </div>
    </ScrollArea>
  );
}
