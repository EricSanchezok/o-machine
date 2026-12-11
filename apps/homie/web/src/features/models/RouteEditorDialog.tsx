import { useEffect, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import type {
  OracleProviderItem,
  OracleRouteItem,
  OracleRouteTarget,
  OracleSnapshot,
} from '@/bridge/generated';
import { ArrowDownIcon, ArrowUpIcon, CloseIcon, PlusIcon } from '@/design/icons';
import { Button, Dialog, IconButton, Input, Select } from '@/design/primitives';
import { ModelIdField } from '@/features/models/ModelIdField';

interface EditableTargetRow extends OracleRouteTarget {
  rowId: number;
}

export interface RouteEditorDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  editing: OracleRouteItem | null;
  providers: OracleProviderItem[];
  onSaved: (snapshot: OracleSnapshot) => void;
}

/**
 * Minimal dialog for editing an ordered failover route with catalog-assisted model selection
 * and priority reordering.
 */
export function RouteEditorDialog({
  open,
  onOpenChange,
  editing,
  providers,
  onSaved,
}: RouteEditorDialogProps) {
  const [alias, setAlias] = useState('');
  const [targets, setTargets] = useState<EditableTargetRow[]>([]);
  const [saving, setSaving] = useState(false);
  const nextRowIdRef = useRef(1);

  const defaultProviderId = providers.find((p) => p.enabled)?.id ?? providers[0]?.id ?? '';

  useEffect(() => {
    if (!open) return;
    setAlias(editing?.alias ?? '');
    const initial =
      editing && editing.targets.length > 0
        ? editing.targets.map((t) => ({ ...t, rowId: nextRowIdRef.current++ }))
        : [{ provider: defaultProviderId, model: '', rowId: nextRowIdRef.current++ }];
    setTargets(initial);
  }, [defaultProviderId, editing, open]);

  function updateTarget(rowId: number, patch: Partial<OracleRouteTarget>) {
    setTargets((prev) => prev.map((item) => (item.rowId === rowId ? { ...item, ...patch } : item)));
  }

  function addTarget() {
    setTargets((prev) => [
      ...prev,
      { provider: defaultProviderId, model: '', rowId: nextRowIdRef.current++ },
    ]);
  }

  function moveTarget(index: number, delta: -1 | 1) {
    setTargets((prev) => {
      const nextIndex = index + delta;
      if (nextIndex < 0 || nextIndex >= prev.length) return prev;
      const copy = [...prev];
      const [moved] = copy.splice(index, 1);
      if (moved) copy.splice(nextIndex, 0, moved);
      return copy;
    });
  }

  function removeTarget(rowId: number) {
    setTargets((prev) => (prev.length > 1 ? prev.filter((item) => item.rowId !== rowId) : prev));
  }

  async function handleSave() {
    const cleanedAlias = alias.trim();
    const cleanedTargets = targets
      .map((t) => ({ provider: t.provider.trim(), model: t.model.trim() }))
      .filter((t) => t.provider.length > 0 && t.model.length > 0);
    if (!cleanedAlias || cleanedTargets.length === 0) {
      toast.error('请填写别名并添加至少一个模型');
      return;
    }
    setSaving(true);
    try {
      const updated = await homieBridge.putOracleRoute({
        alias: cleanedAlias,
        targets: cleanedTargets,
      });
      onSaved(updated);
      toast.success(`已保存 ${cleanedAlias}`);
      onOpenChange(false);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSaving(false);
    }
  }

  const providerOptions = providers.map((p) => ({ value: p.id, label: p.id }));

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title={editing ? `编辑 · ${editing.alias}` : '添加容灾路由'}
      footer={
        <>
          <Button variant="ghost" size="sm" disabled={saving} onClick={() => onOpenChange(false)}>
            取消
          </Button>
          <Button variant="primary" size="sm" disabled={saving} onClick={() => void handleSave()}>
            {saving ? '保存中…' : '保存'}
          </Button>
        </>
      }
    >
      <div className="space-y-4">
        <div className="space-y-1">
          <label htmlFor="route-alias" className="text-2xs font-medium text-muted">
            别名
          </label>
          <Input
            id="route-alias"
            disabled={Boolean(editing)}
            value={alias}
            onChange={(ev) => setAlias(ev.target.value)}
            placeholder="default / smart / fast"
            className="h-8 font-mono text-xs"
          />
        </div>

        <div className="space-y-2">
          <div className="flex items-center justify-between">
            <span className="text-2xs font-medium text-muted">主备顺序</span>
            <Button variant="soft" size="sm" onClick={addTarget}>
              <PlusIcon className="h-3 w-3" />
              <span>添加</span>
            </Button>
          </div>

          <div className="space-y-2">
            {targets.map((target, idx) => (
              <div key={target.rowId} className="flex items-center gap-1.5 rounded-md bg-wash p-2">
                {providerOptions.length > 0 ? (
                  <Select
                    value={target.provider}
                    onValueChange={(val) => updateTarget(target.rowId, { provider: val })}
                    options={providerOptions}
                    label="选择供应商"
                    className="w-32 min-w-[112px] shrink-0"
                  />
                ) : (
                  <Input
                    value={target.provider}
                    onChange={(ev) => updateTarget(target.rowId, { provider: ev.target.value })}
                    placeholder="供应商"
                    className="h-8 w-28 shrink-0 font-mono text-xs"
                  />
                )}

                <ModelIdField
                  providerId={target.provider}
                  value={target.model}
                  onChange={(next) => updateTarget(target.rowId, { model: next })}
                  placeholder="选择或输入模型 ID"
                />

                {targets.length > 1 ? (
                  <div className="flex shrink-0 items-center">
                    <IconButton
                      label="上移"
                      disabled={idx === 0}
                      onClick={() => moveTarget(idx, -1)}
                      className="h-6 w-6"
                    >
                      <ArrowUpIcon className="h-3 w-3" />
                    </IconButton>
                    <IconButton
                      label="下移"
                      disabled={idx === targets.length - 1}
                      onClick={() => moveTarget(idx, 1)}
                      className="h-6 w-6"
                    >
                      <ArrowDownIcon className="h-3 w-3" />
                    </IconButton>
                    <IconButton
                      label="移除"
                      onClick={() => removeTarget(target.rowId)}
                      className="h-6 w-6"
                    >
                      <CloseIcon className="h-3 w-3" />
                    </IconButton>
                  </div>
                ) : null}
              </div>
            ))}
          </div>
        </div>
      </div>
    </Dialog>
  );
}
