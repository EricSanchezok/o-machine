import { useEffect, useMemo, useState } from 'react';
import { homieBridge } from '@/bridge/client';
import type { OracleCatalogModel } from '@/bridge/generated';
import { selectActiveMachineName, useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import { formatCompactNumber } from '@/design/format';
import { CaretDownIcon, CheckIcon, SearchIcon } from '@/design/icons';
import { Input, Popover } from '@/design/primitives';

const catalogModelsCache = new Map<string, OracleCatalogModel[]>();
let cachedMachineKey: string | null = null;

export interface ModelIdFieldProps {
  id?: string;
  providerId: string;
  value: string;
  onChange: (value: string) => void;
  placeholder?: string;
  className?: string;
}

/**
 * Monospace model ID input paired with a catalog-backed suggestion dropdown for `providerId`.
 * Opening the dropdown always lists all active catalog models for the provider (never locking
 * out siblings due to the current field value) while preserving full free-text Day-0 input.
 */
export function ModelIdField({
  id,
  providerId,
  value,
  onChange,
  placeholder = '模型 ID',
  className,
}: ModelIdFieldProps) {
  const activeMachineName = useHomieStore(selectActiveMachineName);
  const [open, setOpen] = useState(false);
  const [filter, setFilter] = useState('');
  const [models, setModels] = useState<OracleCatalogModel[]>([]);
  const [loading, setLoading] = useState(false);

  const normalizedProvider = providerId.trim();

  useEffect(() => {
    if (cachedMachineKey !== activeMachineName) {
      catalogModelsCache.clear();
      cachedMachineKey = activeMachineName;
    }
    if (!normalizedProvider) {
      setModels([]);
      return;
    }
    const cacheKey = `${activeMachineName ?? ''}:${normalizedProvider}`;
    const cached = catalogModelsCache.get(cacheKey);
    if (cached) {
      setModels(cached);
      return;
    }
    let cancelled = false;
    setLoading(true);
    void homieBridge
      .queryOracleCatalog({ query: null, providerId: normalizedProvider })
      .then((res) => {
        if (cancelled) return;
        const active = res.models.filter((m) => !m.deprecated);
        catalogModelsCache.set(cacheKey, active);
        setModels(active);
      })
      .catch(() => {
        if (!cancelled) setModels([]);
      })
      .finally(() => {
        if (!cancelled) setLoading(false);
      });
    return () => {
      cancelled = true;
    };
  }, [activeMachineName, normalizedProvider]);

  const filtered = useMemo(() => {
    const q = filter.trim().toLowerCase();
    const list = q ? models.filter((m) => m.id.toLowerCase().includes(q)) : models;
    return list.slice(0, 40);
  }, [filter, models]);

  const hasCatalog = models.length > 0;

  return (
    <div className={cn('relative flex min-w-0 flex-1 items-center', className)}>
      <Input
        id={id}
        value={value}
        onChange={(ev) => onChange(ev.target.value)}
        placeholder={placeholder}
        className={cn('h-8 font-mono text-xs', hasCatalog && 'pr-7')}
      />
      {hasCatalog ? (
        <Popover
          open={open}
          onOpenChange={(nextOpen) => {
            setOpen(nextOpen);
            if (!nextOpen) setFilter('');
          }}
          align="end"
          sideOffset={6}
          className="w-[260px] p-1.5"
          trigger={
            <button
              type="button"
              aria-label="选择目录模型"
              className="absolute right-1 flex h-6 w-6 cursor-pointer items-center justify-center rounded-sm text-muted transition-colors outline-none hover:bg-wash-hover hover:text-primary"
            >
              <CaretDownIcon className="h-3 w-3" />
            </button>
          }
        >
          <div className="space-y-1">
            {models.length > 6 ? (
              <div className="relative">
                <SearchIcon className="pointer-events-none absolute top-1/2 left-2.5 h-3 w-3 -translate-y-1/2 text-muted" />
                <Input
                  value={filter}
                  onChange={(ev) => setFilter(ev.target.value)}
                  placeholder="筛选模型"
                  className="h-7 pl-7 font-mono text-2xs"
                />
              </div>
            ) : null}
            <div className="homie-scroll max-h-56 space-y-0.5 overflow-y-auto">
              {loading ? (
                <p className="px-2 py-2 text-2xs text-muted">加载中…</p>
              ) : filtered.length === 0 ? (
                <p className="px-2 py-2 text-2xs text-muted">无匹配模型</p>
              ) : (
                filtered.map((item) => {
                  const selected = value === item.id;
                  const ctx =
                    item.maxContextTokens > 0 ? formatCompactNumber(item.maxContextTokens) : '';
                  return (
                    <button
                      key={item.id}
                      type="button"
                      onClick={() => {
                        onChange(item.id);
                        setOpen(false);
                        setFilter('');
                      }}
                      className={cn(
                        'flex w-full cursor-pointer items-center justify-between gap-2 rounded-sm px-2 py-1.5 text-left text-xs transition-colors outline-none',
                        selected
                          ? 'bg-accent-wash font-medium text-primary'
                          : 'text-secondary hover:bg-wash-hover hover:text-primary',
                      )}
                    >
                      <span className="min-w-0 truncate font-mono">{item.id}</span>
                      <span className="flex shrink-0 items-center gap-1.5">
                        {ctx ? <span className="font-mono text-2xs text-muted">{ctx}</span> : null}
                        {selected ? <CheckIcon className="h-3 w-3 text-accent" /> : null}
                      </span>
                    </button>
                  );
                })
              )}
            </div>
          </div>
        </Popover>
      ) : null}
    </div>
  );
}
