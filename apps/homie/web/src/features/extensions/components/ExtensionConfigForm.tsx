import { useEffect, useState } from 'react';
import { useForm } from 'react-hook-form';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import { cn } from '@/design/cn';
import { CheckCircleIcon, CheckIcon, CloseIcon, KeyIcon, PlusIcon } from '@/design/icons';
import { Badge, Button, EmptyState, Input, Select, Skeleton, Switch } from '@/design/primitives';

interface VisibleWhenSpec {
  field: string;
  equals?: unknown;
  in?: unknown[];
}

export interface ExtensionConfigFieldSpec {
  key: string;
  type: 'string' | 'integer' | 'number' | 'boolean' | 'enum' | 'string_list';
  title?: string;
  description?: string;
  required?: boolean;
  secret?: boolean;
  default?: unknown;
  min?: number;
  max?: number;
  options?: string[];
  suggestions?: string[];
  visible_when?: VisibleWhenSpec | null;
}

interface ExtensionConfigViewPayload {
  schema?: {
    fields?: ExtensionConfigFieldSpec[];
    test_action?: string | null;
  };
  values?: Record<string, unknown>;
  effective_values?: Record<string, unknown>;
  secrets?: Record<string, { is_set?: boolean }>;
  missing_required?: string[];
}

function isFieldVisible(
  field: ExtensionConfigFieldSpec,
  watched: Record<string, unknown>,
  effective: Record<string, unknown>,
): boolean {
  const cond = field.visible_when;
  if (!cond) return true;
  const current = watched[cond.field] ?? effective[cond.field];
  if (cond.equals !== undefined) {
    return current === cond.equals;
  }
  if (Array.isArray(cond.in)) {
    return cond.in.includes(current);
  }
  return true;
}

export interface ExtensionConfigFormProps {
  extensionId: string;
  onSaved?: () => void;
}

/**
 * Universal L0 schema-driven configuration renderer powered by `react-hook-form`.
 *
 * Reads `[[config.fields]]` directly from `ext.config.get` — supporting `boolean`, `enum`,
 * `integer`, `number`, `string`, redacted `secret`, `suggestions`, `string_list` chips,
 * `visible_when` conditional fields, and live `ext.config.test` probing with zero raw JSON.
 */
export function ExtensionConfigForm({ extensionId, onSaved }: ExtensionConfigFormProps) {
  const [configView, setConfigView] = useState<ExtensionConfigViewPayload | null>(null);
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);
  const [testing, setTesting] = useState(false);
  const [unsetKeys, setUnsetKeys] = useState<Set<string>>(new Set());
  const [listDrafts, setListDrafts] = useState<Record<string, string>>({});

  const form = useForm<Record<string, unknown>>({ defaultValues: {} });
  const watched = form.watch();

  useEffect(() => {
    let active = true;
    setLoading(true);
    setUnsetKeys(new Set());
    void homieBridge
      .getExtensionConfig(extensionId)
      .then((raw) => {
        if (!active) return;
        const parsed = JSON.parse(raw) as ExtensionConfigViewPayload;
        setConfigView(parsed);
        const initial: Record<string, unknown> = {};
        for (const field of parsed.schema?.fields ?? []) {
          if (field.secret) {
            initial[field.key] = '';
          } else if (parsed.values && field.key in parsed.values) {
            initial[field.key] = parsed.values[field.key];
          } else if (parsed.effective_values && field.key in parsed.effective_values) {
            initial[field.key] = parsed.effective_values[field.key];
          } else if (field.default !== undefined) {
            initial[field.key] = field.default;
          } else if (field.type === 'boolean') {
            initial[field.key] = false;
          } else if (field.type === 'string_list') {
            initial[field.key] = [];
          } else {
            initial[field.key] = '';
          }
        }
        form.reset(initial);
      })
      .catch(() => {
        if (active) setConfigView(null);
      })
      .finally(() => {
        if (active) setLoading(false);
      });
    return () => {
      active = false;
    };
  }, [extensionId, form]);

  const fields = configView?.schema?.fields ?? [];
  const effective = configView?.effective_values ?? {};

  const handleSave = form.handleSubmit(async (values) => {
    setSaving(true);
    try {
      const setPayload: Record<string, unknown> = {};
      for (const field of fields) {
        if (unsetKeys.has(field.key)) continue;
        const raw = values[field.key];
        if (field.secret) {
          if (typeof raw === 'string' && raw.trim().length > 0) {
            setPayload[field.key] = raw.trim();
          }
          continue;
        }
        if (field.type === 'integer') {
          const parsed = typeof raw === 'number' ? raw : Number.parseInt(String(raw ?? ''), 10);
          if (!Number.isNaN(parsed)) setPayload[field.key] = parsed;
        } else if (field.type === 'number') {
          const parsed = typeof raw === 'number' ? raw : Number.parseFloat(String(raw ?? ''));
          if (!Number.isNaN(parsed)) setPayload[field.key] = parsed;
        } else if (field.type === 'boolean') {
          setPayload[field.key] = Boolean(raw);
        } else if (field.type === 'string_list') {
          setPayload[field.key] = Array.isArray(raw) ? raw : [];
        } else if (typeof raw === 'string' && raw.length > 0) {
          setPayload[field.key] = raw;
        }
      }

      await homieBridge.patchExtensionConfig({
        id: extensionId,
        setJson: JSON.stringify(setPayload),
        unset: Array.from(unsetKeys),
      });
      setUnsetKeys(new Set());
      toast.success('配置已保存并热更新');
      onSaved?.();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSaving(false);
    }
  });

  async function handleTest() {
    setTesting(true);
    try {
      const raw = await homieBridge.testExtensionConfig(extensionId);
      const parsed = JSON.parse(raw) as { ok?: boolean; message?: string };
      if (parsed.ok) {
        toast.success(parsed.message ?? '配置校验与连接正常');
      } else {
        toast.error(parsed.message ?? '配置测试未通过');
      }
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setTesting(false);
    }
  }

  if (loading) {
    return (
      <div className="space-y-3 py-2">
        <Skeleton className="h-12" />
        <Skeleton className="h-12" />
        <Skeleton className="h-12" />
      </div>
    );
  }

  if (fields.length === 0) {
    return <EmptyState label="此扩展无需额外配置" className="py-8" />;
  }

  return (
    <form onSubmit={(ev) => void handleSave(ev)} className="space-y-4">
      <div className="space-y-3.5">
        {fields.map((field) => {
          if (!isFieldVisible(field, watched, effective)) return null;
          const label = field.title ?? field.key;
          const val = watched[field.key];
          const secretSet = Boolean(configView?.secrets?.[field.key]?.is_set);
          const markedUnset = unsetKeys.has(field.key);
          const missing = configView?.missing_required?.includes(field.key) ?? false;

          if (field.type === 'boolean') {
            return (
              <div
                key={field.key}
                className="flex items-center justify-between gap-4 rounded-md bg-wash px-3.5 py-2.5"
              >
                <div className="min-w-0">
                  <p className="text-xs font-medium text-primary">{label}</p>
                  {field.description ? (
                    <p className="mt-0.5 text-2xs text-muted">{field.description}</p>
                  ) : null}
                </div>
                <Switch
                  label={label}
                  checked={Boolean(val)}
                  onCheckedChange={(checked) =>
                    form.setValue(field.key, checked, { shouldDirty: true })
                  }
                />
              </div>
            );
          }

          if (field.type === 'enum' && field.options && field.options.length > 0) {
            const strVal = typeof val === 'string' ? val : (field.options[0] ?? '');
            return (
              <div key={field.key} className="space-y-1.5">
                <div className="flex items-center justify-between gap-2">
                  <span className="text-xs font-medium text-primary">{label}</span>
                  {missing ? <Badge tone="warn">必填</Badge> : null}
                </div>
                {field.description ? (
                  <p className="text-2xs text-muted">{field.description}</p>
                ) : null}
                {field.options.length <= 4 ? (
                  <div className="flex flex-wrap gap-1.5">
                    {field.options.map((opt) => (
                      <button
                        key={opt}
                        type="button"
                        onClick={() => form.setValue(field.key, opt, { shouldDirty: true })}
                        className={cn(
                          'cursor-pointer rounded-pill px-3 py-1 text-xs font-medium transition-colors',
                          strVal === opt
                            ? 'homie-tactile-accent text-accent-fg'
                            : 'bg-wash text-secondary hover:bg-wash-hover hover:text-primary',
                        )}
                      >
                        {opt}
                      </button>
                    ))}
                  </div>
                ) : (
                  <Select
                    value={strVal}
                    onValueChange={(next) => form.setValue(field.key, next, { shouldDirty: true })}
                    options={field.options.map((opt) => ({ value: opt, label: opt }))}
                    ariaLabel={label}
                    className="w-full"
                  />
                )}
              </div>
            );
          }

          if (field.type === 'string_list') {
            const list = Array.isArray(val) ? (val as string[]) : [];
            const draftItem = listDrafts[field.key] ?? '';
            return (
              <div key={field.key} className="space-y-1.5">
                <span className="text-xs font-medium text-primary">{label}</span>
                {field.description ? (
                  <p className="text-2xs text-muted">{field.description}</p>
                ) : null}
                <div className="flex flex-wrap gap-1.5">
                  {list.map((item) => (
                    <span
                      key={item}
                      className="inline-flex items-center gap-1 rounded-pill bg-wash px-2.5 py-0.5 font-mono text-2xs text-primary"
                    >
                      <span>{item}</span>
                      <button
                        type="button"
                        aria-label={`移除 ${item}`}
                        onClick={() =>
                          form.setValue(
                            field.key,
                            list.filter((entry) => entry !== item),
                            { shouldDirty: true },
                          )
                        }
                        className="cursor-pointer text-muted hover:text-err"
                      >
                        <CloseIcon className="h-2.5 w-2.5" />
                      </button>
                    </span>
                  ))}
                </div>
                <div className="flex items-center gap-1.5">
                  <Input
                    value={draftItem}
                    onChange={(ev) =>
                      setListDrafts((prev) => ({ ...prev, [field.key]: ev.target.value }))
                    }
                    placeholder="输入条目后点击添加"
                    className="h-8 text-xs"
                  />
                  <Button
                    variant="soft"
                    size="sm"
                    onClick={() => {
                      const next = draftItem.trim();
                      if (!next || list.includes(next)) return;
                      form.setValue(field.key, [...list, next], { shouldDirty: true });
                      setListDrafts((prev) => ({ ...prev, [field.key]: '' }));
                    }}
                  >
                    <PlusIcon className="h-3.5 w-3.5" />
                  </Button>
                </div>
              </div>
            );
          }

          return (
            <div key={field.key} className="space-y-1.5">
              <div className="flex items-center justify-between gap-2">
                <span className="inline-flex items-center gap-1 text-xs font-medium text-primary">
                  {field.secret ? <KeyIcon className="h-3 w-3 text-muted" /> : null}
                  <span>{label}</span>
                </span>
                <div className="flex items-center gap-1.5">
                  {missing ? <Badge tone="warn">必填</Badge> : null}
                  {field.secret && secretSet && !markedUnset ? (
                    <>
                      <Badge tone="ok">已安全存储</Badge>
                      <button
                        type="button"
                        onClick={() => setUnsetKeys((prev) => new Set(prev).add(field.key))}
                        className="cursor-pointer text-2xs text-muted underline hover:text-err"
                      >
                        清除
                      </button>
                    </>
                  ) : markedUnset ? (
                    <Badge tone="warn">保存后清除</Badge>
                  ) : null}
                </div>
              </div>
              {field.description ? (
                <p className="text-2xs text-muted">{field.description}</p>
              ) : null}
              <Input
                type={
                  field.secret
                    ? 'password'
                    : field.type === 'integer' || field.type === 'number'
                      ? 'number'
                      : 'text'
                }
                min={field.min}
                max={field.max}
                step={field.type === 'integer' ? 1 : 'any'}
                value={typeof val === 'string' || typeof val === 'number' ? String(val) : ''}
                placeholder={
                  field.secret && secretSet
                    ? '留空则保留现有密钥'
                    : field.default !== undefined
                      ? `默认 ${String(field.default)}`
                      : field.key
                }
                onChange={(ev) => {
                  if (markedUnset) {
                    setUnsetKeys((prev) => {
                      const next = new Set(prev);
                      next.delete(field.key);
                      return next;
                    });
                  }
                  form.setValue(field.key, ev.target.value, { shouldDirty: true });
                }}
                className="h-8 font-mono text-xs"
              />
              {field.suggestions && field.suggestions.length > 0 ? (
                <div className="flex flex-wrap gap-1">
                  {field.suggestions.slice(0, 6).map((sugg) => (
                    <button
                      key={sugg}
                      type="button"
                      onClick={() => form.setValue(field.key, sugg, { shouldDirty: true })}
                      className="cursor-pointer rounded-pill bg-wash px-2 py-0.5 font-mono text-2xs text-secondary hover:bg-wash-hover hover:text-primary"
                    >
                      {sugg}
                    </button>
                  ))}
                </div>
              ) : null}
            </div>
          );
        })}
      </div>

      <div className="flex items-center justify-end gap-2 border-t border-hairline pt-3">
        {configView?.schema?.test_action ? (
          <Button
            size="sm"
            variant="soft"
            disabled={testing || saving}
            onClick={() => void handleTest()}
          >
            <CheckCircleIcon className="h-3.5 w-3.5" />
            <span>{testing ? '检测中…' : '测试连接'}</span>
          </Button>
        ) : null}
        <Button size="sm" variant="primary" type="submit" disabled={saving}>
          <CheckIcon className="h-3.5 w-3.5" />
          <span>{saving ? '保存中…' : '保存配置'}</span>
        </Button>
      </div>
    </form>
  );
}
