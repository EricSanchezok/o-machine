import { useHomieStore } from '@/bridge/store';
import { SignalIcon } from '@/design/icons';
import { Badge, EmptyState, ScrollArea, SectionGroup } from '@/design/primitives';
import { ExtensionConfigForm } from '@/features/extensions/ExtensionConfigForm';
import {
  type ExtensionViewProps,
  resolveExtensionDescription,
  resolveExtensionName,
} from '@/features/extensions/views/registry';

/**
 * Clean L1 interface-contract slot ready for upcoming extensions (`mcp@1`, `memory@1`,
 * `scheduler@1`). Automatically renders the extension's declarative `ExtensionConfigForm` and
 * live custom Signal stream as soon as the extension connects on `oms`.
 */
export default function ExtensionSlotView({ label, extension, services }: ExtensionViewProps) {
  const recentSignals = useHomieStore((s) => s.extensions.recentSignals);
  const title = extension ? resolveExtensionName(extension) : label;
  const description = extension ? resolveExtensionDescription(extension, services) : null;
  const matchedSignals = extension
    ? recentSignals
        .filter((sig) => sig.sourceLabel.includes(extension.id))
        .slice(-10)
        .reverse()
    : [];

  return (
    <ScrollArea className="h-full" viewportClassName="px-6 py-5">
      <div className="mx-auto max-w-3xl space-y-6 pb-4">
        <div className="homie-row-luminous flex items-center justify-between gap-3 rounded-lg px-4 py-3.5">
          <div className="min-w-0">
            <h2 className="truncate text-sm font-semibold text-primary">{title}</h2>
            {description ? (
              <p className="mt-0.5 text-xs leading-relaxed text-muted">{description}</p>
            ) : null}
          </div>
          <Badge tone={extension?.health === 'running' ? 'ok' : 'neutral'} className="shrink-0">
            {extension ? `v${extension.version}` : '等待安装'}
          </Badge>
        </div>

        {extension ? (
          <SectionGroup title="扩展配置" description="声明式表单由扩展 Schema 自动生成">
            <div className="p-4">
              <ExtensionConfigForm extensionId={extension.id} />
            </div>
          </SectionGroup>
        ) : null}

        <SectionGroup title="实时信号动态">
          {matchedSignals.length === 0 ? (
            <EmptyState
              icon={<SignalIcon className="h-6 w-6" />}
              label={`等待 ${label} 推送实时信号`}
              className="py-10"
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
      </div>
    </ScrollArea>
  );
}
