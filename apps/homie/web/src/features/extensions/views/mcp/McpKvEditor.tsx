import { cn } from '@/design/cn';
import { LockIcon, LockOpenIcon, TrashIcon } from '@/design/icons';
import { IconButton, Input } from '@/design/primitives';
import { isSensitiveKey, usesEnvPlaceholder } from '@/features/extensions/views/mcp/parseQuickAdd';

export interface KvEntryDraft {
  id: string;
  key: string;
  value: string;
  secret: boolean;
  secretTouched: boolean;
}

export function makeKvDraftRow(key = '', value = '', secret = false): KvEntryDraft {
  return {
    id: `${Date.now()}-${Math.random().toString(36).slice(2, 7)}`,
    key,
    value,
    secret,
    secretTouched: secret,
  };
}

export function updateKvRowWithSensitivity(
  rows: readonly KvEntryDraft[],
  id: string,
  patch: Partial<KvEntryDraft>,
): KvEntryDraft[] {
  return rows.map((row) => {
    if (row.id !== id) return row;
    const next = { ...row, ...patch };
    if (!next.secretTouched && (patch.key !== undefined || patch.value !== undefined)) {
      next.secret = isSensitiveKey(next.key) && !usesEnvPlaceholder(next.value);
    }
    return next;
  });
}

export interface McpKvRowListProps {
  rows: readonly KvEntryDraft[];
  onChange: (next: KvEntryDraft[]) => void;
  keyPlaceholder?: string;
  valuePlaceholder?: string;
  secretPlaceholder?: string;
  /** When true, locks rows as secret-only without displaying the plain/secret toggle button. */
  secretOnly?: boolean;
  keyWidthClass?: string;
}

/**
 * Shared key-value / secret-vault row editor used by both `McpAddDialog` and `McpServerConfigTab`.
 */
export function McpKvRowList({
  rows,
  onChange,
  keyPlaceholder = '名称',
  valuePlaceholder = '值',
  secretPlaceholder = '加密存入保险库',
  secretOnly = false,
  keyWidthClass = 'w-36',
}: McpKvRowListProps) {
  if (rows.length === 0) return null;

  return (
    <div className="space-y-1.5">
      {rows.map((row) => {
        const isSecret = secretOnly || row.secret;
        return (
          <div key={row.id} className="flex items-center gap-1.5">
            <Input
              value={row.key}
              onChange={(ev) =>
                onChange(
                  secretOnly
                    ? rows.map((item) =>
                        item.id === row.id ? { ...item, key: ev.target.value } : item,
                      )
                    : updateKvRowWithSensitivity(rows, row.id, { key: ev.target.value }),
                )
              }
              placeholder={keyPlaceholder}
              className={cn(keyWidthClass, 'shrink-0 font-mono text-xs')}
            />
            <Input
              type={isSecret ? 'password' : 'text'}
              value={row.value}
              onChange={(ev) =>
                onChange(
                  secretOnly
                    ? rows.map((item) =>
                        item.id === row.id ? { ...item, value: ev.target.value } : item,
                      )
                    : updateKvRowWithSensitivity(rows, row.id, { value: ev.target.value }),
                )
              }
              placeholder={isSecret ? secretPlaceholder : valuePlaceholder}
              className="min-w-0 flex-1 font-mono text-xs"
            />
            {!secretOnly ? (
              <IconButton
                label={row.secret ? '加密存入保险库（点击切为明文）' : '明文配置（点击切为加密）'}
                onClick={() =>
                  onChange(
                    updateKvRowWithSensitivity(rows, row.id, {
                      secret: !row.secret,
                      secretTouched: true,
                    }),
                  )
                }
                className={cn(row.secret && 'text-ok')}
              >
                {row.secret ? (
                  <LockIcon className="h-3.5 w-3.5" />
                ) : (
                  <LockOpenIcon className="h-3.5 w-3.5" />
                )}
              </IconButton>
            ) : null}
            <IconButton
              label="移除"
              onClick={() => onChange(rows.filter((item) => item.id !== row.id))}
            >
              <TrashIcon className="h-3.5 w-3.5" />
            </IconButton>
          </div>
        );
      })}
    </div>
  );
}
