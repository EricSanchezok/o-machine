import { toast } from 'sonner';
import type { ThemeMode } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { Badge, Button, Card, ScrollArea, Section, Switch } from '@/design/primitives';

const THEME_OPTIONS: { id: ThemeMode; label: string }[] = [
  { id: 'system', label: 'System' },
  { id: 'light', label: 'Light' },
  { id: 'dark', label: 'Dark' },
];

export function SettingsView() {
  const settings = useHomieStore((s) => s.settings);
  const updateSettings = useHomieStore((s) => s.updateSettings);
  const { preferences } = settings;

  async function selectTheme(theme: ThemeMode) {
    await updateSettings({ theme });
    toast.success(`Theme switched to ${theme}`);
  }

  return (
    <ScrollArea className="h-full" viewportClassName="space-y-4 pr-1">
      <Section
        title="Appearance"
        description="Single semantic token table drives every surface and primitive identically."
      >
        <Card className="flex items-center justify-between gap-2">
          <span className="text-sm text-primary">Theme</span>
          <div className="flex items-center gap-1">
            {THEME_OPTIONS.map((opt) => (
              <Button
                key={opt.id}
                size="sm"
                variant={preferences.theme === opt.id ? 'primary' : 'ghost'}
                onClick={() => void selectTheme(opt.id)}
              >
                {opt.label}
              </Button>
            ))}
          </div>
        </Card>
      </Section>

      <Section title="Companion Behavior">
        <Card className="space-y-3">
          <div className="flex items-center justify-between gap-3">
            <div>
              <p className="text-sm font-medium text-primary">Do Not Disturb</p>
              <p className="text-xs text-muted">
                Silence proactive bubbles and put Homie to sleep.
              </p>
            </div>
            <Switch
              label="Toggle Do Not Disturb"
              checked={preferences.dnd}
              onCheckedChange={(dnd) => void updateSettings({ dnd })}
            />
          </div>

          <div className="flex items-center justify-between gap-3 border-t border-border-subtle pt-3">
            <div>
              <p className="text-sm font-medium text-primary">Pet Always on Top</p>
              <p className="text-xs text-muted">
                Keep the floating stage visible above other apps.
              </p>
            </div>
            <Switch
              label="Toggle Pet Always on Top"
              checked={preferences.petAlwaysOnTop}
              onCheckedChange={(petAlwaysOnTop) => void updateSettings({ petAlwaysOnTop })}
            />
          </div>

          <div className="flex items-center justify-between gap-3 border-t border-border-subtle pt-3">
            <div>
              <p className="text-sm font-medium text-primary">Launch at Login</p>
              <p className="text-xs text-muted">Managed via tauri-plugin-autostart.</p>
            </div>
            <Switch
              label="Toggle Launch at Login"
              checked={preferences.launchAtLogin}
              onCheckedChange={(launchAtLogin) => void updateSettings({ launchAtLogin })}
            />
          </div>
        </Card>
      </Section>

      <Section title="Shortcuts & Storage">
        <Card className="space-y-2.5">
          <div className="flex items-center justify-between gap-2">
            <span className="text-sm text-secondary">Global Wake Shortcut</span>
            <Badge tone="neutral">{preferences.wakeShortcut}</Badge>
          </div>
          <div className="flex items-center justify-between gap-2 border-t border-border-subtle pt-2.5">
            <span className="text-sm text-secondary">Data Directory</span>
            <span className="max-w-52 truncate font-mono text-xs text-muted">
              {settings.dataDir}
            </span>
          </div>
        </Card>
      </Section>
    </ScrollArea>
  );
}
