import { useEffect, useState } from 'react';
import { homieBridge } from '@/bridge/client';
import type { BotCapabilityGroupItem, BotMountedScope } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { Button, Switch } from '@/design/primitives';
import { type CapabilityEdit, selectedCapabilities } from '@/features/bots/capabilities';

const capabilityNames: Record<string, string> = {
  memory: '记忆库',
  scheduler: '定时任务',
  todo: '待办清单',
  speech: '语音',
  location: '位置',
  browser: '浏览器',
  mcp: '外部工具',
  embodied: '具身控制',
  ui: '交互内容',
};

function capabilityName(group: BotCapabilityGroupItem) {
  const service = group.interface?.split('@')[0];
  return (
    (service && capabilityNames[service]) ||
    group.claim?.trim() ||
    group.owner?.replace(/^ext:/, '') ||
    group.name.replace(/^ext_/, '').replaceAll('_', ' ')
  );
}

interface BotCapabilitiesProps {
  projectBound: boolean;
  scope: BotMountedScope;
  edit: CapabilityEdit | null;
  onEdit: (edit: CapabilityEdit) => void;
  disabled: boolean;
  policyLocked: boolean;
}

export function BotCapabilities({
  projectBound,
  scope,
  edit,
  onEdit,
  disabled,
  policyLocked,
}: BotCapabilitiesProps) {
  const session = useHomieStore((s) => s.machine.session);
  const connected = useHomieStore((s) => s.machine.connection === 'connected');
  const services = useHomieStore((s) =>
    s.extensions.controlServices
      .map((service) => [service.namespace, service.interface].join(':'))
      .join('\0'),
  );
  const [catalog, setCatalog] = useState<BotCapabilityGroupItem[] | null>(null);
  const [failed, setFailed] = useState(false);
  const [attempt, setAttempt] = useState(0);

  useEffect(() => {
    // A fresh catalog is scoped to this open sheet and this connection.
    void session;
    void services;
    void attempt;
    if (!connected) return;
    let current = true;
    setCatalog(null);
    setFailed(false);
    void homieBridge
      .listBotCapabilityGroups()
      .then((groups) => {
        if (current) setCatalog(groups);
      })
      .catch(() => {
        if (current) setFailed(true);
      });
    return () => {
      current = false;
    };
  }, [attempt, connected, services, session]);

  if (failed || !connected) {
    return (
      <div className="flex items-center justify-between gap-3 px-4 py-3 text-xs text-muted">
        暂时无法查看能力，已有设置会保留。
        {connected && (
          <Button size="sm" variant="ghost" onClick={() => setAttempt(attempt + 1)}>
            重试
          </Button>
        )}
      </div>
    );
  }
  if (!catalog) return <p className="px-4 py-3 text-xs text-muted">正在读取能力…</p>;

  const groups = catalog.filter((group) => !group.isWorkspace);
  const selected = selectedCapabilities(scope, catalog, edit);
  const inherit = !projectBound && (edit?.kind ?? scope.kind) === 'all';
  const names = new Map<string, number>();
  for (const group of groups) {
    const name = capabilityName(group);
    names.set(name, (names.get(name) ?? 0) + 1);
  }

  if (policyLocked) {
    return (
      <div className="space-y-2 px-4 py-3 text-xs text-muted">
        <p>此分身使用自定义权限。更换项目前需改为手动选择能力，保存后将替换原来的权限设置。</p>
        {!disabled && (
          <Button
            type="button"
            size="sm"
            variant="ghost"
            onClick={() => onEdit({ kind: 'selected', groups: [] })}
          >
            改为手动选择
          </Button>
        )}
      </div>
    );
  }

  return (
    <>
      {projectBound ? (
        <p className="px-4 py-2.5 text-xs text-secondary">工作区权限跟随所选项目。</p>
      ) : (
        <div className="flex items-center justify-between gap-3 px-4 py-2.5 text-xs text-primary">
          继承全部可用能力
          <Switch
            label="继承全部可用能力"
            checked={inherit}
            disabled={disabled}
            onCheckedChange={(checked) =>
              onEdit(checked ? { kind: 'all' } : { kind: 'selected', groups: selected })
            }
          />
        </div>
      )}
      {!inherit &&
        groups.map((group) => {
          const name = capabilityName(group);
          const label =
            names.get(name) === 1
              ? name
              : `${name} · ${group.owner?.replace(/^ext:/, '') ?? group.name}`;
          return (
            <div key={group.name} className="flex items-center justify-between gap-3 px-4 py-2.5">
              <span className="min-w-0 truncate text-xs font-medium text-primary">{label}</span>
              <Switch
                label={label}
                disabled={disabled}
                checked={selected.includes(group.name)}
                onCheckedChange={(checked) =>
                  onEdit({
                    kind: 'selected',
                    groups: checked
                      ? [...selected, group.name]
                      : selected.filter((key) => key !== group.name),
                  })
                }
              />
            </div>
          );
        })}
    </>
  );
}
