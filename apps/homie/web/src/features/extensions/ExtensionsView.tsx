import { FolderLock, Puzzle } from 'lucide-react';
import { toast } from 'sonner';
import { homieBridge } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';
import { Badge, Card, EmptyState, ScrollArea, Section, Switch } from '@/design/primitives';

export function ExtensionsView() {
  const extensions = useHomieStore((s) => s.extensions);
  const localWorkspace = useHomieStore((s) => s.workspace);
  const remoteExtensions = extensions.extensions;

  async function handleToggleWorkspace(enabled: boolean) {
    try {
      await homieBridge.configureWorkspace({
        enabled,
        rootDir: localWorkspace.rootDir,
      });
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Unable to configure local workspace.';
      toast.info('Local workspace sidecar', { description: message });
    }
  }

  return (
    <ScrollArea className="h-full" viewportClassName="space-y-4 pr-1">
      <Section
        title="Local Workspace Sidecar"
        description="Optional sandboxed oms-ext-workspace owned exclusively by Homie (opt-in, off by default)."
      >
        <Card className="flex items-center justify-between gap-3">
          <div className="flex min-w-0 items-start gap-2.5">
            <FolderLock className="mt-0.5 h-4 w-4 shrink-0 text-accent" />
            <div className="min-w-0 space-y-0.5">
              <div className="flex items-center gap-2">
                <p className="text-sm font-medium text-primary">Homie Local Workspace</p>
                <Badge tone={localWorkspace.status === 'running' ? 'ok' : 'neutral'}>
                  {localWorkspace.status}
                </Badge>
              </div>
              <p className="truncate font-mono text-xs text-muted">
                {localWorkspace.rootDir ?? '~/.o-machine-homie/workspace (sandboxed)'}
              </p>
            </div>
          </div>
          <Switch
            label="Toggle Homie local workspace sidecar"
            checked={localWorkspace.enabled}
            onCheckedChange={(checked) => void handleToggleWorkspace(checked)}
          />
        </Card>
      </Section>

      <Section
        title="Cloud Extensions"
        description="Mounted extensions discovered dynamically via ext.list and control.list."
      >
        {remoteExtensions.length === 0 ? (
          <EmptyState
            icon={<Puzzle className="h-5 w-5" />}
            title="No paired O-Machine server"
            description="Pair Homie with your oms server to inspect mounted memory, scheduler, browser, and MCP extensions."
          />
        ) : (
          <div className="space-y-2">
            {remoteExtensions.map((ext) => (
              <Card key={ext.id} className="flex items-center justify-between gap-2">
                <div className="min-w-0">
                  <p className="truncate text-sm font-medium text-primary">{ext.name}</p>
                  <p className="truncate font-mono text-xs text-muted">
                    {ext.packageId} · v{ext.version}
                  </p>
                </div>
                <Badge
                  tone={ext.health === 'running' ? 'ok' : ext.health === 'failed' ? 'err' : 'warn'}
                >
                  {ext.health}
                </Badge>
              </Card>
            ))}
          </div>
        )}
      </Section>
    </ScrollArea>
  );
}
