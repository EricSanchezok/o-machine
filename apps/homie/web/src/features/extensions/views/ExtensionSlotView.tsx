import { useHomieStore } from '@/bridge/store';
import { SignalIcon } from '@/design/icons';
import { Badge, EmptyState, SectionGroup } from '@/design/primitives';
import { ExtensionPageShell } from '@/features/extensions/components/ExtensionPageShell';
import {
  type ExtensionViewProps,
  resolveExtensionDescription,
  resolveExtensionName,
} from '@/features/extensions/views/registry';

/**
 * Clean fallback L1 interface-contract view for extensions awaiting a dedicated domain panel
 * (`mcp@1`, `scheduler@1`, etc.). Keeps configuration tucked behind the unified top-bar modal
 * rather than filling the primary canvas with raw schema forms.
 */
export default function ExtensionSlotView({ label, extension, services }: ExtensionViewProps) {
  const recentSignals = useHomieStore((s) => s.extensions.recentSignals);
  const title = extension ? resolveExtensionName(extension) : label;
  const description = extension ? resolveExtensionDescription(extension, services) : null;
  const matchedSignals = extension
    ? recentSignals
        .filter((sig) => sig.sourceLabel.includes(extension.id))
        .slice(-15)
        .reverse()
    : [];

  return (
    <ExtensionPageShell
      extension={extension}
      maxWidth="3xl"
      toolbarLeft={
        <div className="flex min-w-0 items-center gap-2">
          <span className="truncate text-sm font-semibold text-primary">{title}</span>
          <Badge tone={extension?.health === 'running' ? 'ok' : 'neutral'} className="shrink-0">
            {extension ? `v${extension.version}` : '等待安装'}
          </Badge>
        </div>
      }
    >
      {description ? (
        <p className="homie-row-luminous rounded-lg px-4 py-3 text-xs leading-relaxed text-secondary">
          {description}
        </p>
      ) : null}

      <SectionGroup title="实时信号动态">
        {matchedSignals.length === 0 ? (
          <EmptyState
            icon={<SignalIcon className="h-6 w-6" />}
            label={`等待 ${title} 推送实时信号`}
            className="py-12"
          />
        ) : (
          matchedSignals.map((sig) => (
            <div key={sig.id} className="flex items-center justify-between gap-3 px-4 py-2.5">
              <div className="min-w-0">
                <p className="truncate font-mono text-2xs font-medium text-accent">{sig.name}</p>
                <p className="mt-0.5 truncate font-mono text-2xs text-secondary">
                  {sig.payloadJson}
                </p>
              </div>
              <span className="shrink-0 font-mono text-2xs text-muted">
                {new Date(sig.tsMs).toLocaleTimeString()}
              </span>
            </div>
          ))
        )}
      </SectionGroup>
    </ExtensionPageShell>
  );
}
