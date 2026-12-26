import { useMemo, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { cn } from '@/design/cn';
import {
  EditIcon,
  EyeIcon,
  ModelsIcon,
  MoreIcon,
  PlusIcon,
  RefreshIcon,
  TrashIcon,
  UrgentIcon,
} from '@/design/icons';
import {
  Badge,
  Button,
  ConfirmDialog,
  EmptyState,
  IconButton,
  MenuItem,
  Popover,
  SectionGroup,
  Select,
  type SelectOption,
  SettingRow,
  Skeleton,
  StatusDot,
} from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  ACTION_MODE_LABELS,
  type ActionMode,
  ALL_ACTION_MODES,
  type BodySummary,
  type CerebellumCatalogProtocol,
  type CerebellumSummary,
  type CerebellumTestReport,
  formatEndpointHost,
  type RemoveResponse,
  resolveBodyDisplayName,
  resolveCerebellumDisplayName,
} from '@/features/extensions/views/embodied/types';

export interface EmbodiedCerebellumsTabProps {
  namespace: string;
  cerebellums: CerebellumSummary[];
  modeDefaults: Partial<Record<ActionMode, string>>;
  catalog: CerebellumCatalogProtocol[];
  bodies: BodySummary[];
  loading: boolean;
  onAddCerebellum: () => void;
  onEditCerebellum: (item: CerebellumSummary) => void;
  onMutated: () => void;
}

const UNSET_SLOT_VALUE = '__unset__';

export function EmbodiedCerebellumsTab({
  namespace,
  cerebellums,
  modeDefaults,
  catalog,
  bodies,
  loading,
  onAddCerebellum,
  onEditCerebellum,
  onMutated,
}: EmbodiedCerebellumsTabProps) {
  const [patchingMode, setPatchingMode] = useState<ActionMode | null>(null);
  const [testingId, setTestingId] = useState<string | null>(null);
  const [openMenuId, setOpenMenuId] = useState<string | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<CerebellumSummary | null>(null);
  const [deleteBusy, setDeleteBusy] = useState(false);

  const protocolLabels = useMemo(
    () => new Map(catalog.map((p) => [p.protocol, p.display_name])),
    [catalog],
  );

  const cerebellumNames = useMemo(
    () => new Map(cerebellums.map((c) => [c.spec.id, resolveCerebellumDisplayName(c)])),
    [cerebellums],
  );

  async function handleSelectModeDefault(mode: ActionMode, nextId: string) {
    if (patchingMode) return;
    const currentId = modeDefaults[mode];
    if (nextId === UNSET_SLOT_VALUE) {
      if (!currentId) return;
      setPatchingMode(mode);
      try {
        await callExtensionJson<CerebellumSummary>(namespace, 'cerebellum.patch', {
          id: currentId,
          clear_default_for_mode: mode,
        });
        toast.success(`已清空「${ACTION_MODE_LABELS[mode]}」默认小脑`);
        onMutated();
      } catch (err) {
        toast.error(formatBridgeError(err));
      } finally {
        setPatchingMode(null);
      }
      return;
    }

    if (nextId === currentId) return;
    setPatchingMode(mode);
    try {
      await callExtensionJson<CerebellumSummary>(namespace, 'cerebellum.patch', {
        id: nextId,
        set_default_for_mode: mode,
      });
      toast.success(`已更新「${ACTION_MODE_LABELS[mode]}」默认小脑`);
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setPatchingMode(null);
    }
  }

  async function handleTest(item: CerebellumSummary) {
    if (testingId) return;
    setTestingId(item.spec.id);
    try {
      const report = await callExtensionJson<CerebellumTestReport>(namespace, 'cerebellum.test', {
        id: item.spec.id,
      });
      const label = resolveCerebellumDisplayName(item);
      if (report.ok) {
        toast.success(
          item.circuit_open
            ? `${label} 已恢复 · ${report.latency_ms} ms`
            : `${label} 连接正常 · ${report.latency_ms} ms`,
        );
      } else {
        toast.error(formatBridgeError(report.message, `${label} 连接失败，请检查配置后重试。`));
      }
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setTestingId(null);
    }
  }

  async function handleConfirmDelete() {
    if (!deleteTarget) return;
    setDeleteBusy(true);
    try {
      await callExtensionJson<RemoveResponse>(namespace, 'cerebellum.remove', {
        id: deleteTarget.spec.id,
      });
      toast.success(`已删除小脑 ${resolveCerebellumDisplayName(deleteTarget)}`);
      setDeleteTarget(null);
      onMutated();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setDeleteBusy(false);
    }
  }

  const deleteImpactNote = useMemo(() => {
    if (!deleteTarget) return null;
    const id = deleteTarget.spec.id;
    const boundBodies = bodies
      .filter((b) => b.spec.default_cerebellum_id === id || b.session.active_cerebellum_id === id)
      .map(resolveBodyDisplayName);
    const affectedModes = ALL_ACTION_MODES.filter((mode) => modeDefaults[mode] === id).map(
      (m) => ACTION_MODE_LABELS[m],
    );
    const notes: string[] = [];
    if (boundBodies.length > 0) {
      notes.push(`正被身体「${boundBodies.join('、')}」使用`);
    }
    if (affectedModes.length > 0) {
      notes.push(`正作为「${affectedModes.join('、')}」默认小脑`);
    }
    return notes.length > 0 ? `当前${notes.join('，且')}，删除后对应绑定将回退或清空。` : null;
  }, [bodies, deleteTarget, modeDefaults]);

  if (loading) {
    return (
      <div className="space-y-4">
        <Skeleton className="h-36 w-full rounded-lg" />
        <Skeleton className="h-28 w-full rounded-lg" />
      </div>
    );
  }

  return (
    <div className="space-y-5">
      {/* Global ActionMode default slots (mirrors ModelsView default slots) */}
      {cerebellums.length > 0 ? (
        <SectionGroup title="模式默认">
          {ALL_ACTION_MODES.map((mode) => {
            const compatible = cerebellums.filter((c) =>
              c.spec.supported_action_modes.includes(mode),
            );
            const currentId = modeDefaults[mode] ?? UNSET_SLOT_VALUE;
            const options: SelectOption[] = [
              { value: UNSET_SLOT_VALUE, label: '未指定' },
              ...compatible.map((c) => ({
                value: c.spec.id,
                label: resolveCerebellumDisplayName(c),
                description: c.spec.model ?? formatEndpointHost(c.spec.endpoint),
              })),
            ];
            return (
              <SettingRow key={mode} label={ACTION_MODE_LABELS[mode]}>
                <Select
                  value={currentId}
                  onValueChange={(next) => void handleSelectModeDefault(mode, next)}
                  options={options}
                  disabled={patchingMode !== null || compatible.length === 0}
                  align="end"
                  label={`${ACTION_MODE_LABELS[mode]}默认小脑`}
                  className="w-[216px]"
                />
              </SettingRow>
            );
          })}
        </SectionGroup>
      ) : null}

      {/* Registered Cerebellums */}
      {cerebellums.length === 0 ? (
        <div className="homie-row-luminous rounded-lg">
          <EmptyState
            icon={<ModelsIcon className="h-7 w-7" />}
            label="尚未配置小脑模型"
            action={
              <Button size="sm" variant="primary" onClick={onAddCerebellum}>
                <PlusIcon className="h-3.5 w-3.5" />
                <span>添加小脑</span>
              </Button>
            }
            className="py-14"
          />
        </div>
      ) : (
        <SectionGroup title={`已配置小脑（${cerebellums.length}）`}>
          {cerebellums.map((item) => {
            const title = resolveCerebellumDisplayName(item);
            const protocolName = protocolLabels.get(item.spec.protocol) ?? item.spec.protocol;
            const dotTone = item.circuit_open
              ? 'err'
              : item.consecutive_failures > 0
                ? 'warn'
                : 'ok';
            const subtitle = item.spec.model
              ? `${protocolName} · ${item.spec.model}`
              : `${protocolName} · ${formatEndpointHost(item.spec.endpoint)}`;
            const isTesting = testingId === item.spec.id;

            return (
              <div
                key={item.spec.id}
                className="space-y-1.5 px-4 py-3 transition-colors hover:bg-wash"
              >
                <div className="flex items-center justify-between gap-3">
                  <div className="flex min-w-0 flex-1 items-center gap-2.5">
                    <StatusDot
                      tone={dotTone}
                      tooltip={
                        item.circuit_open
                          ? `熔断已打开（连续失败 ${item.consecutive_failures} 次）`
                          : item.consecutive_failures > 0
                            ? `最近失败 ${item.consecutive_failures} 次`
                            : '健康'
                      }
                    />
                    <div className="min-w-0 flex-1">
                      <div className="flex flex-wrap items-center gap-2">
                        <span className="truncate text-sm font-medium text-primary">{title}</span>
                        {item.circuit_open ? (
                          <Badge tone="err" className="text-2xs">
                            已熔断
                          </Badge>
                        ) : null}
                        {item.spec.supports_vision ? (
                          <span
                            title="支持视觉帧输入"
                            className="inline-flex items-center gap-0.5 text-2xs text-muted"
                          >
                            <EyeIcon className="h-3 w-3" />
                            <span>视觉</span>
                          </span>
                        ) : null}
                        {item.spec.supports_vision && item.spec.fallback_id ? (
                          <span aria-hidden="true" className="text-2xs text-muted/60">
                            ·
                          </span>
                        ) : null}
                        {item.spec.fallback_id ? (
                          <span className="truncate text-2xs text-muted">
                            兜底 →{' '}
                            {cerebellumNames.get(item.spec.fallback_id) ?? item.spec.fallback_id}
                          </span>
                        ) : null}
                      </div>
                      <p className="mt-0.5 truncate text-2xs text-muted">{subtitle}</p>
                    </div>
                  </div>

                  <div className="flex shrink-0 items-center gap-2">
                    {typeof item.last_latency_ms === 'number' ? (
                      <span className="font-mono text-2xs text-muted tabular-nums">
                        {item.last_latency_ms} ms
                      </span>
                    ) : null}
                    <Button
                      size="sm"
                      variant={item.circuit_open ? 'primary' : 'soft'}
                      disabled={testingId !== null}
                      onClick={() => void handleTest(item)}
                    >
                      {isTesting ? (
                        <RefreshIcon className="h-3.5 w-3.5 animate-spin" />
                      ) : (
                        <UrgentIcon className="h-3.5 w-3.5" />
                      )}
                      <span>{item.circuit_open ? '恢复测试' : '测试'}</span>
                    </Button>

                    <Popover
                      open={openMenuId === item.spec.id}
                      onOpenChange={(open) => setOpenMenuId(open ? item.spec.id : null)}
                      align="end"
                      className="w-36 space-y-0.5 p-1"
                      trigger={
                        <IconButton label="更多操作" tooltipSide="top" className="h-7 w-7">
                          <MoreIcon className="h-4 w-4" />
                        </IconButton>
                      }
                    >
                      <MenuItem
                        icon={<EditIcon className="h-3.5 w-3.5" />}
                        onClick={() => {
                          setOpenMenuId(null);
                          onEditCerebellum(item);
                        }}
                      >
                        编辑配置
                      </MenuItem>
                      <MenuItem
                        icon={<TrashIcon className="h-3.5 w-3.5" />}
                        tone="danger"
                        onClick={() => {
                          setOpenMenuId(null);
                          setDeleteTarget(item);
                        }}
                      >
                        删除小脑
                      </MenuItem>
                    </Popover>
                  </div>
                </div>

                {item.last_error ? (
                  <p
                    className={cn(
                      'truncate pl-5 text-2xs',
                      item.circuit_open ? 'text-err' : 'text-warn',
                    )}
                  >
                    {formatBridgeError(
                      item.last_error,
                      item.circuit_open
                        ? '连续出错，已暂停调用。请检查配置后重新测试。'
                        : '最近一次调用未成功，请检查连接。',
                    )}
                  </p>
                ) : null}
              </div>
            );
          })}
        </SectionGroup>
      )}

      <ConfirmDialog
        open={deleteTarget !== null}
        onOpenChange={(open) => {
          if (!open) setDeleteTarget(null);
        }}
        title="删除小脑"
        confirmLabel="确认删除"
        tone="danger"
        busy={deleteBusy}
        onConfirm={handleConfirmDelete}
      >
        {deleteTarget ? (
          <div className="space-y-2 text-xs leading-relaxed text-secondary">
            <p>
              确定删除小脑{' '}
              <span className="font-medium text-primary">
                {resolveCerebellumDisplayName(deleteTarget)}
              </span>
              ？将永久移除该小脑配置及其在 Vault 中存储的 API 密钥。
            </p>
            {deleteImpactNote ? <p className="text-err">{deleteImpactNote}</p> : null}
          </div>
        ) : null}
      </ConfirmDialog>
    </div>
  );
}
