import { useMemo, useState } from 'react';
import type { OracleAvailableModel, OracleProviderItem, OracleRouteItem } from '@/bridge/generated';
import { cn } from '@/design/cn';
import { formatCompactNumber } from '@/design/format';
import { CaretDownIcon, CheckIcon, PlusIcon, SearchIcon } from '@/design/icons';
import { Input, Popover, StatusDot, type StatusDotTone } from '@/design/primitives';

export interface ModelPickerProps {
  /** Explicit bound value, or `null` when inheriting `default_model` (`同主脑`). */
  value: string | null;
  /** Semantic indicator dot tone and tooltip for the current slot. */
  tone: StatusDotTone;
  tooltip: string;
  /** Whether this slot supports clearing back to its fallback chain (`bot`/`utility`/`arbiter`). */
  allowInherit?: boolean;
  /** Concise fallback label displayed when inheriting (e.g. `同主脑` or `同辅助`). */
  inheritLabel?: string;
  disabled?: boolean;
  providers: readonly OracleProviderItem[];
  routes: readonly OracleRouteItem[];
  models: readonly OracleAvailableModel[];
  onSelect: (next: string | null) => void;
  onAddProvider: () => void;
}

/**
 * Grouped searchable model & failover-route Combobox popover for OMS default model slots.
 * Supports picking routes, picking catalog/configured provider models, typing arbitrary Day-0
 * `<provider>/<model>` IDs, clearing back to `同主脑`, and jumping straight to `+ 添加供应商`.
 */
export function ModelPicker({
  value,
  tone,
  tooltip,
  allowInherit = false,
  inheritLabel = '同主脑',
  disabled = false,
  providers,
  routes,
  models,
  onSelect,
  onAddProvider,
}: ModelPickerProps) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState('');

  const trimmedQuery = query.trim();
  const normalizedQuery = trimmedQuery.toLowerCase();

  const filteredRoutes = useMemo(() => {
    const active = routes.filter((r) => r.enabled);
    if (!normalizedQuery) return active;
    return active.filter(
      (r) =>
        r.alias.toLowerCase().includes(normalizedQuery) ||
        r.targets.some(
          (t) =>
            t.provider.toLowerCase().includes(normalizedQuery) ||
            t.model.toLowerCase().includes(normalizedQuery),
        ),
    );
  }, [normalizedQuery, routes]);

  const groupedModels = useMemo(() => {
    const enabledProviderIds = new Set(providers.filter((p) => p.enabled).map((p) => p.id));
    const byProvider = new Map<string, OracleAvailableModel[]>();

    for (const item of models) {
      if (enabledProviderIds.size > 0 && !enabledProviderIds.has(item.provider)) continue;
      const qualified = `${item.provider}/${item.model}`.toLowerCase();
      if (normalizedQuery && !qualified.includes(normalizedQuery)) continue;
      const list = byProvider.get(item.provider) ?? [];
      list.push(item);
      byProvider.set(item.provider, list);
    }

    return Array.from(byProvider.entries())
      .sort(([a], [b]) => a.localeCompare(b))
      .map(([providerId, items]) => ({
        providerId,
        items: items.slice(0, normalizedQuery ? 40 : 24),
        totalCount: items.length,
      }));
  }, [models, normalizedQuery, providers]);

  const exactOptionExists = useMemo(() => {
    if (!trimmedQuery) return true;
    if (routes.some((r) => r.alias === trimmedQuery)) return true;
    return models.some((m) => `${m.provider}/${m.model}` === trimmedQuery);
  }, [models, routes, trimmedQuery]);

  function choose(next: string | null) {
    setOpen(false);
    setQuery('');
    onSelect(next);
  }

  const displayText = value ?? (allowInherit ? inheritLabel : '选择模型');
  const isMutedDisplay = value === null || value.trim().length === 0;

  return (
    <Popover
      open={open}
      onOpenChange={(nextOpen) => {
        setOpen(nextOpen);
        if (!nextOpen) setQuery('');
      }}
      align="end"
      sideOffset={6}
      className="w-[300px] p-1.5"
      trigger={
        <button
          type="button"
          disabled={disabled}
          className={cn(
            'inline-flex h-8 w-[216px] cursor-pointer items-center justify-between gap-2 rounded-sm bg-wash px-2.5 text-xs transition-colors outline-none hover:bg-wash-hover disabled:pointer-events-none disabled:opacity-45',
            isMutedDisplay ? 'text-muted' : 'font-medium text-primary',
          )}
        >
          <span className="flex min-w-0 items-center gap-2">
            <StatusDot tone={tone} tooltip={tooltip} />
            <span className="truncate font-mono text-xs">{displayText}</span>
          </span>
          <CaretDownIcon className="h-3 w-3 shrink-0 text-muted" />
        </button>
      }
    >
      <div className="space-y-1.5">
        <div className="relative">
          <SearchIcon className="pointer-events-none absolute top-1/2 left-2.5 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
          <Input
            value={query}
            onChange={(ev) => setQuery(ev.target.value)}
            onKeyDown={(ev) => {
              if (ev.key === 'Enter' && trimmedQuery) {
                ev.preventDefault();
                choose(trimmedQuery);
              }
            }}
            placeholder="搜索或输入 provider/model"
            className="h-7.5 pl-8 font-mono text-2xs"
          />
        </div>

        <div className="homie-scroll max-h-64 space-y-1.5 overflow-y-auto px-0.5 py-0.5">
          {allowInherit && value !== null && !normalizedQuery ? (
            <button
              type="button"
              onClick={() => choose(null)}
              className="flex w-full cursor-pointer items-center justify-between rounded-sm px-2 py-1.5 text-left text-xs text-secondary transition-colors outline-none hover:bg-wash-hover hover:text-primary"
            >
              <span>{inheritLabel}</span>
              <span className="text-2xs text-muted">恢复默认</span>
            </button>
          ) : null}

          {trimmedQuery && !exactOptionExists ? (
            <button
              type="button"
              onClick={() => choose(trimmedQuery)}
              className="flex w-full cursor-pointer items-center justify-between gap-2 rounded-sm bg-accent-wash px-2 py-1.5 text-left text-xs text-primary transition-colors outline-none hover:bg-wash-hover"
            >
              <span className="truncate font-mono">{trimmedQuery}</span>
              <span className="shrink-0 text-2xs text-accent">使用</span>
            </button>
          ) : null}

          {filteredRoutes.length > 0 ? (
            <div className="space-y-0.5">
              <p className="px-2 pt-1 text-2xs font-medium text-muted">容灾路由</p>
              {filteredRoutes.map((route) => {
                const selected = value === route.alias;
                const first = route.targets[0];
                return (
                  <button
                    key={route.alias}
                    type="button"
                    onClick={() => choose(route.alias)}
                    className={cn(
                      'flex w-full cursor-pointer items-center justify-between gap-2 rounded-sm px-2 py-1.5 text-left text-xs transition-colors outline-none',
                      selected
                        ? 'bg-accent-wash font-medium text-primary'
                        : 'text-secondary hover:bg-wash-hover hover:text-primary',
                    )}
                  >
                    <span className="min-w-0 truncate font-mono">{route.alias}</span>
                    <span className="flex shrink-0 items-center gap-1.5">
                      {first ? (
                        <span className="max-w-[128px] truncate font-mono text-2xs text-muted">
                          {first.provider}/{first.model}
                        </span>
                      ) : null}
                      {selected ? <CheckIcon className="h-3 w-3 text-accent" /> : null}
                    </span>
                  </button>
                );
              })}
            </div>
          ) : null}

          {groupedModels.map((group) => (
            <div key={group.providerId} className="space-y-0.5">
              <p className="px-2 pt-1 font-mono text-2xs font-medium text-muted">
                {group.providerId}
              </p>
              {group.items.map((item) => {
                const qualified = `${item.provider}/${item.model}`;
                const selected = value === qualified;
                const ctx =
                  item.maxContextTokens > 0 ? formatCompactNumber(item.maxContextTokens) : '';
                return (
                  <button
                    key={qualified}
                    type="button"
                    onClick={() => choose(qualified)}
                    className={cn(
                      'flex w-full cursor-pointer items-center justify-between gap-2 rounded-sm px-2 py-1.5 text-left text-xs transition-colors outline-none',
                      selected
                        ? 'bg-accent-wash font-medium text-primary'
                        : 'text-secondary hover:bg-wash-hover hover:text-primary',
                    )}
                  >
                    <span className="min-w-0 truncate font-mono">{item.model}</span>
                    <span className="flex shrink-0 items-center gap-1.5">
                      {ctx ? <span className="font-mono text-2xs text-muted">{ctx}</span> : null}
                      {selected ? <CheckIcon className="h-3 w-3 text-accent" /> : null}
                    </span>
                  </button>
                );
              })}
            </div>
          ))}

          {filteredRoutes.length === 0 && groupedModels.length === 0 && !trimmedQuery ? (
            <p className="px-2 py-3 text-center text-2xs text-muted">暂无可选模型</p>
          ) : null}
        </div>

        <div className="border-t border-hairline pt-1">
          <button
            type="button"
            onClick={() => {
              setOpen(false);
              setQuery('');
              onAddProvider();
            }}
            className="flex w-full cursor-pointer items-center gap-1.5 rounded-sm px-2 py-1.5 text-xs font-medium text-secondary transition-colors outline-none hover:bg-wash-hover hover:text-primary"
          >
            <PlusIcon className="h-3.5 w-3.5" />
            <span>添加供应商</span>
          </button>
        </div>
      </div>
    </Popover>
  );
}
