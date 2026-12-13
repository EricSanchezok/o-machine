import type {
  OracleAvailableModel,
  OracleProviderItem,
  OracleReasoningEffort,
  OracleRouteItem,
  OracleSnapshot,
} from '@/bridge/generated';
import type { SelectOption, StatusDotTone } from '@/design/primitives';

export type SlotRole = 'default' | 'bot' | 'utility' | 'arbiter';

export type EffortSelectValue = 'auto' | OracleReasoningEffort;

export const SLOT_LABELS: Record<SlotRole, string> = {
  default: '主脑',
  bot: '分身',
  utility: '辅助',
  arbiter: '仲裁',
};

export const REASONING_EFFORT_OPTIONS: readonly SelectOption<EffortSelectValue>[] = [
  { value: 'auto', label: '自动' },
  { value: 'off', label: '关' },
  { value: 'low', label: '低' },
  { value: 'medium', label: '中' },
  { value: 'high', label: '高' },
  { value: 'max', label: '最大' },
];

export interface ResolvedSlotState {
  tone: StatusDotTone;
  tooltip: string;
  inherited: boolean;
  effectiveValue: string;
  supportsReasoning: boolean | null;
  routeAlias: string | null;
  providerIds: string[];
}

export interface ProviderUsageState {
  tone: StatusDotTone;
  tooltip: string;
  usedBy: SlotRole[];
  usedByRoutes: string[];
}

export interface RouteUsageState {
  tone: StatusDotTone;
  tooltip: string;
  usedBy: SlotRole[];
  brokenProviders: Set<string>;
}

export interface OracleUsageGraph {
  slots: Record<SlotRole, ResolvedSlotState>;
  providers: Map<string, ProviderUsageState>;
  routes: Map<string, RouteUsageState>;
}

function isLocalBaseUrl(baseUrl: string): boolean {
  try {
    const host = new URL(baseUrl).hostname.toLowerCase();
    return (
      host === 'localhost' || host === '127.0.0.1' || host === '::1' || host.endsWith('.local')
    );
  } catch {
    return false;
  }
}

export function formatProviderHost(baseUrl: string): string {
  const trimmed = baseUrl.trim();
  if (!trimmed) return '';
  try {
    const parsed = new URL(trimmed);
    const path = parsed.pathname.replace(/\/+$/, '');
    return path && path !== '/' ? `${parsed.host}${path}` : parsed.host;
  } catch {
    return trimmed.replace(/^https?:\/\//i, '').replace(/\/+$/, '');
  }
}

export function formatSlotNames(roles: readonly SlotRole[]): string {
  return roles.map((r) => SLOT_LABELS[r]).join(' · ');
}

function splitQualified(value: string): [string, string] | null {
  const slash = value.indexOf('/');
  if (slash <= 0 || slash >= value.length - 1) return null;
  const provider = value.slice(0, slash).trim();
  const model = value.slice(slash + 1).trim();
  if (!provider || !model) return null;
  return [provider, model];
}

function findModelSpec(
  models: readonly OracleAvailableModel[],
  provider: string,
  model: string,
): OracleAvailableModel | undefined {
  return models.find((m) => m.provider === provider && m.model === model);
}

function providerHealth(
  provider: OracleProviderItem | undefined,
  id: string,
): {
  tone: 'ok' | 'warn' | 'err';
  reason: string;
} {
  if (!provider) {
    return { tone: 'err', reason: `未配置 ${id}` };
  }
  if (!provider.enabled) {
    return { tone: 'err', reason: `${id} 已停用` };
  }
  if (!provider.hasApiKey && !isLocalBaseUrl(provider.baseUrl)) {
    return { tone: 'warn', reason: `${id} 未设密钥` };
  }
  return { tone: 'ok', reason: '正常' };
}

/**
 * Resolves a single slot value mirroring `crates/oracle/src/router.rs`:
 * 1) explicit route alias -> 2) `<provider>/<model>` -> 3) bare catalog/configured model ID.
 */
function resolveSlotReference(
  explicitValue: string | null,
  fallbackValue: string,
  inheritLabel: string,
  providersById: Map<string, OracleProviderItem>,
  routesByAlias: Map<string, OracleRouteItem>,
  models: readonly OracleAvailableModel[],
): ResolvedSlotState {
  const inherited = explicitValue === null;
  const effectiveValue = (explicitValue ?? fallbackValue).trim();

  if (!effectiveValue) {
    return {
      tone: inherited ? 'idle' : 'err',
      tooltip: inherited ? inheritLabel : '未配置模型',
      inherited,
      effectiveValue: '',
      supportsReasoning: null,
      routeAlias: null,
      providerIds: [],
    };
  }

  // 1. Explicit failover route alias.
  const route = routesByAlias.get(effectiveValue);
  if (route) {
    const providerIds = Array.from(new Set(route.targets.map((t) => t.provider)));
    const primaryTarget = route.targets[0];
    const primarySpec = primaryTarget
      ? findModelSpec(models, primaryTarget.provider, primaryTarget.model)
      : undefined;

    if (!route.enabled) {
      return {
        tone: 'err',
        tooltip: `${route.alias} 已停用`,
        inherited,
        effectiveValue,
        supportsReasoning: primarySpec?.supportsReasoning ?? null,
        routeAlias: route.alias,
        providerIds,
      };
    }

    const statuses = route.targets.map((t) =>
      providerHealth(providersById.get(t.provider), t.provider),
    );
    const readyCount = statuses.filter((s) => s.tone === 'ok').length;
    const anyWarn = statuses.some((s) => s.tone === 'warn');
    const anyErr = statuses.some((s) => s.tone === 'err');

    let tone: StatusDotTone = 'ok';
    let tooltip = primaryTarget ? `${primaryTarget.provider}/${primaryTarget.model}` : route.alias;
    if (readyCount === 0 && !anyWarn) {
      tone = 'err';
      tooltip = statuses[0]?.reason ?? '无可用供应商';
    } else if (readyCount === 0 && anyWarn) {
      tone = 'warn';
      tooltip = statuses.find((s) => s.tone === 'warn')?.reason ?? '未设密钥';
    } else if (anyErr || anyWarn) {
      tone = 'warn';
      tooltip = '部分备用节点不可用';
    } else if (inherited) {
      tone = 'idle';
      tooltip = `${inheritLabel} (${effectiveValue})`;
    }

    return {
      tone,
      tooltip,
      inherited,
      effectiveValue,
      supportsReasoning: primarySpec?.supportsReasoning ?? null,
      routeAlias: route.alias,
      providerIds,
    };
  }

  // 2. Qualified `<provider>/<model>` (preserves OpenRouter sub-slashes).
  const qualified = splitQualified(effectiveValue);
  if (qualified) {
    const [providerId, modelId] = qualified;
    const health = providerHealth(providersById.get(providerId), providerId);
    const spec = findModelSpec(models, providerId, modelId);
    const tone: StatusDotTone = health.tone === 'ok' ? (inherited ? 'idle' : 'ok') : health.tone;
    const tooltip =
      health.tone === 'ok'
        ? inherited
          ? `${inheritLabel} (${effectiveValue})`
          : effectiveValue
        : health.reason;

    return {
      tone,
      tooltip,
      inherited,
      effectiveValue,
      supportsReasoning: spec?.supportsReasoning ?? null,
      routeAlias: null,
      providerIds: [providerId],
    };
  }

  // 3. Bare model ID matched against active provider models.
  const matched = models.find((m) => {
    if (m.model !== effectiveValue) return false;
    return Boolean(providersById.get(m.provider)?.enabled);
  });
  if (matched) {
    const health = providerHealth(providersById.get(matched.provider), matched.provider);
    const tone: StatusDotTone = health.tone === 'ok' ? (inherited ? 'idle' : 'ok') : health.tone;
    return {
      tone,
      tooltip:
        health.tone === 'ok'
          ? inherited
            ? `${inheritLabel} (${matched.provider}/${matched.model})`
            : `${matched.provider}/${matched.model}`
          : health.reason,
      inherited,
      effectiveValue,
      supportsReasoning: matched.supportsReasoning,
      routeAlias: null,
      providerIds: [matched.provider],
    };
  }

  return {
    tone: 'err',
    tooltip: `未匹配到 ${effectiveValue}`,
    inherited,
    effectiveValue,
    supportsReasoning: null,
    routeAlias: null,
    providerIds: [],
  };
}

/**
 * Resolves a single specialist Bot's optional `model` override against the server's `OracleSnapshot`
 * (`bot.model ?? defaults.botModel ?? defaults.defaultModel`), returning exact status dot tone,
 * tooltip, and reasoning support identical to `ModelsView`.
 */
export function resolveBotModelState(
  explicitModel: string | null,
  snapshot: OracleSnapshot,
): ResolvedSlotState {
  const providersById = new Map(snapshot.providers.map((p) => [p.id, p]));
  const routesByAlias = new Map(snapshot.routes.map((r) => [r.alias, r]));
  const fallback = snapshot.defaults.botModel?.trim() || snapshot.defaults.defaultModel;
  return resolveSlotReference(
    explicitModel,
    fallback,
    '同分身默认',
    providersById,
    routesByAlias,
    snapshot.models,
  );
}

/**
 * Computes reverse-reference usage and semantic dot states across all 4 kernel slots
 * (`default`, `bot`, `utility`, `arbiter`), configured providers, and failover routes.
 */
export function computeOracleUsage(snapshot: OracleSnapshot): OracleUsageGraph {
  const providersById = new Map(snapshot.providers.map((p) => [p.id, p]));
  const routesByAlias = new Map(snapshot.routes.map((r) => [r.alias, r]));
  const hasExplicitUtility = Boolean(snapshot.defaults.utilityModel?.trim());
  const arbiterFallback = snapshot.defaults.utilityModel?.trim() || snapshot.defaults.defaultModel;
  const arbiterInheritLabel = hasExplicitUtility ? '同辅助' : '同主脑';

  const defaultSlot = resolveSlotReference(
    snapshot.defaults.defaultModel,
    '',
    '同主脑',
    providersById,
    routesByAlias,
    snapshot.models,
  );
  const botSlot = resolveSlotReference(
    snapshot.defaults.botModel,
    snapshot.defaults.defaultModel,
    '同主脑',
    providersById,
    routesByAlias,
    snapshot.models,
  );
  const utilitySlot = resolveSlotReference(
    snapshot.defaults.utilityModel,
    snapshot.defaults.defaultModel,
    '同主脑',
    providersById,
    routesByAlias,
    snapshot.models,
  );
  const arbiterSlot = resolveSlotReference(
    snapshot.defaults.arbiterModel,
    arbiterFallback,
    arbiterInheritLabel,
    providersById,
    routesByAlias,
    snapshot.models,
  );

  const slots: Record<SlotRole, ResolvedSlotState> = {
    default: defaultSlot,
    bot: botSlot,
    utility: utilitySlot,
    arbiter: arbiterSlot,
  };

  // Record explicit slot bindings so tooltips remain crisp (e.g. `主脑`, or `主脑 · 分身`).
  const routeUsedBy = new Map<string, SlotRole[]>();
  const providerUsedBy = new Map<string, SlotRole[]>();

  const registerSlotUsage = (role: SlotRole, state: ResolvedSlotState) => {
    if (state.inherited) return;
    if (state.routeAlias) {
      const list = routeUsedBy.get(state.routeAlias) ?? [];
      if (!list.includes(role)) list.push(role);
      routeUsedBy.set(state.routeAlias, list);
    }
    for (const pid of state.providerIds) {
      const list = providerUsedBy.get(pid) ?? [];
      if (!list.includes(role)) list.push(role);
      providerUsedBy.set(pid, list);
    }
  };

  registerSlotUsage('default', defaultSlot);
  registerSlotUsage('bot', botSlot);
  registerSlotUsage('utility', utilitySlot);
  registerSlotUsage('arbiter', arbiterSlot);

  const providerUsedByRoutes = new Map<string, string[]>();
  const routes = new Map<string, RouteUsageState>();
  for (const route of snapshot.routes) {
    const usedBy = routeUsedBy.get(route.alias) ?? [];
    const brokenProviders = new Set<string>();
    let anyWarn = false;
    for (const target of route.targets) {
      const list = providerUsedByRoutes.get(target.provider) ?? [];
      if (!list.includes(route.alias)) list.push(route.alias);
      providerUsedByRoutes.set(target.provider, list);

      const health = providerHealth(providersById.get(target.provider), target.provider);
      if (health.tone === 'err') {
        brokenProviders.add(target.provider);
      } else if (health.tone === 'warn') {
        anyWarn = true;
      }
    }

    let tone: StatusDotTone;
    let tooltip: string;
    if (!route.enabled) {
      tone = 'err';
      tooltip = '已停用';
    } else if (brokenProviders.size === route.targets.length && route.targets.length > 0) {
      tone = 'err';
      tooltip = '无可用供应商';
    } else if (brokenProviders.size > 0 || anyWarn) {
      tone = 'warn';
      tooltip = '部分节点不可用';
    } else if (usedBy.length > 0) {
      tone = 'ok';
      tooltip = formatSlotNames(usedBy);
    } else {
      tone = 'idle';
      tooltip = '未分配';
    }

    routes.set(route.alias, { tone, tooltip, usedBy, brokenProviders });
  }

  const providers = new Map<string, ProviderUsageState>();
  for (const provider of snapshot.providers) {
    const usedBy = providerUsedBy.get(provider.id) ?? [];
    const usedByRoutes = providerUsedByRoutes.get(provider.id) ?? [];
    const health = providerHealth(provider, provider.id);

    let tone: StatusDotTone;
    let tooltip: string;
    if (health.tone === 'err') {
      tone = 'err';
      tooltip = '已停用';
    } else if (health.tone === 'warn') {
      tone = 'warn';
      tooltip = '未设密钥';
    } else if (usedBy.length > 0) {
      tone = 'ok';
      tooltip = formatSlotNames(usedBy);
    } else {
      tone = 'idle';
      tooltip = '未分配';
    }

    providers.set(provider.id, { tone, tooltip, usedBy, usedByRoutes });
  }

  return { slots, providers, routes };
}
