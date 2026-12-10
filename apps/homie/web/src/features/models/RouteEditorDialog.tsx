import { useEffect, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import type {
  OracleProviderItem,
  OracleRouteItem,
  OracleRouteTarget,
  OracleSnapshot,
} from '@/bridge/generated';
import { CloseIcon, PlusIcon } from '@/design/icons';
import { Button, Dialog, IconButton, Input, Select } from '@/design/primitives';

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
 * Dialog for creating or updating an ordered failover route alias (e.g. `default`, `smart`).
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

  const defaultProviderId = providers[0]?.id ?? '';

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

  function removeTarget(rowId: number) {
    setTargets((prev) => (prev.length > 1 ? prev.filter((item) => item.rowId !== rowId) : prev));
  }

  async function handleSave() {
    const cleanedAlias = alias.trim();
    const cleanedTargets = targets
      .map((t) => ({ provider: t.provider.trim(), model: t.model.trim() }))
      .filter((t) => t.provider.length > 0 && t.model.length > 0);
    if (!cleanedAlias || cleanedTargets.length === 0) {
      toast.error('请填写路由别名以及至少一个供应商与模型目标');
      return;
    }
    setSaving(true);
    try {
      const updated = await homieBridge.putOracleRoute({
        alias: cleanedAlias,
        targets: cleanedTargets,
      });
      onSaved(updated);
      toast.success(`已保存路由 ${cleanedAlias}`);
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
      title={editing ? `编辑路由 · ${editing.alias}` : '新增模型路由'}
      description="按顺序配置主备容灾目标，请求失败时自动顺延至下一个模型"
      footer={
        <Button variant="primary" size="sm" disabled={saving} onClick={() => void handleSave()}>
          {saving ? '保存中…' : '保存路由'}
        </Button>
      }
    >
      <div className="space-y-4">
        <div className="space-y-1">
          <label htmlFor="route-alias" className="text-2xs font-medium text-muted">
            路由别名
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
            <span className="text-2xs font-medium text-muted">容灾目标顺序</span>
            <Button variant="soft" size="sm" onClick={addTarget}>
              <PlusIcon className="h-3 w-3" />
              <span>添加备选</span>
            </Button>
          </div>

          <div className="space-y-2">
            {targets.map((target, idx) => (
              <div key={target.rowId} className="flex items-center gap-2 rounded-md bg-wash p-2">
                <span className="w-5 shrink-0 text-center font-mono text-2xs text-muted">
                  #{idx + 1}
                </span>
                {providerOptions.length > 0 ? (
                  <Select
                    value={target.provider}
                    onValueChange={(val) => updateTarget(target.rowId, { provider: val })}
                    options={providerOptions}
                    ariaLabel="选择供应商"
                    className="w-36 shrink-0"
                  />
                ) : (
                  <Input
                    value={target.provider}
                    onChange={(ev) => updateTarget(target.rowId, { provider: ev.target.value })}
                    placeholder="provider"
                    className="h-8 w-32 shrink-0 font-mono text-xs"
                  />
                )}
                <Input
                  value={target.model}
                  onChange={(ev) => updateTarget(target.rowId, { model: ev.target.value })}
                  placeholder="模型 ID（例如 gpt-5）"
                  className="h-8 min-w-0 flex-1 font-mono text-xs"
                />
                {targets.length > 1 ? (
                  <IconButton
                    label="移除目标"
                    onClick={() => removeTarget(target.rowId)}
                    className="h-7 w-7 shrink-0"
                  >
                    <CloseIcon className="h-3 w-3" />
                  </IconButton>
                ) : null}
              </div>
            ))}
          </div>
        </div>
      </div>
    </Dialog>
  );
}
