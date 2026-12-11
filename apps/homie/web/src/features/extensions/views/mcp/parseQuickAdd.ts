import type {
  AgentExposure,
  McpPinPolicy,
  McpSecretUpdate,
  McpServerSpec,
  McpTransportSpec,
} from '@/features/extensions/views/mcp/types';

export interface ParsedMcpCandidate {
  spec: McpServerSpec;
  secrets: McpSecretUpdate;
  secretKeys: string[];
  plainKeys: string[];
}

export type QuickAddParseResult =
  | {
      ok: true;
      sourceKind: 'mcp_servers_json' | 'native_json' | 'http_url' | 'stdio_command';
      items: ParsedMcpCandidate[];
    }
  | {
      ok: false;
      error: string;
    };

const MAX_SERVER_NAME_LEN = 30;
const NAME_REGEX = /^[a-zA-Z0-9_-]+$/;
const ENV_ASSIGN_REGEX = /^([A-Za-z_][A-Za-z0-9_]*)=(.*)$/;
const WRAPPER_COMMANDS = new Set(['npx', 'uvx', 'bunx', 'pnpx', 'pnpm', 'npm', 'uv', 'docker']);
const HOST_NOISE_PREFIXES = new Set(['mcp', 'api', 'www', 'app', 'server', 'remote']);

/** Mirrors `split_placeholder_vs_secret_map` in `extensions/mcp/src/contract.rs`. */
export function isSensitiveKey(key: string): boolean {
  const lower = key.toLowerCase();
  return (
    lower.includes('token') ||
    lower.includes('secret') ||
    lower.includes('key') ||
    lower.includes('password') ||
    lower.includes('auth') ||
    lower.includes('cookie')
  );
}

export function usesEnvPlaceholder(value: string): boolean {
  return value.includes('${') && value.includes('}');
}

function splitPlainAndSecretMap(raw: Record<string, string>): {
  plain: Record<string, string>;
  secret: Record<string, string>;
} {
  const plain: Record<string, string> = {};
  const secret: Record<string, string> = {};
  for (const [k, v] of Object.entries(raw)) {
    const key = k.trim();
    if (!key) continue;
    if (isSensitiveKey(key) && !usesEnvPlaceholder(v)) {
      secret[key] = v;
    } else {
      plain[key] = v;
    }
  }
  return { plain, secret };
}

export function isValidMcpServerName(name: string): boolean {
  return (
    name.length >= 1 &&
    name.length <= MAX_SERVER_NAME_LEN &&
    NAME_REGEX.test(name) &&
    !name.includes('__') &&
    name !== 'kernel'
  );
}

function sanitizeMcpServerName(raw: string, fallback = 'mcp-server'): string {
  let cleaned = raw
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, '-')
    .replace(/__+/g, '_')
    .replace(/-{2,}/g, '-')
    .replace(/^[-_]+|[-_]+$/g, '');
  if (!cleaned || cleaned === 'kernel') {
    cleaned = fallback;
  }
  return cleaned.slice(0, MAX_SERVER_NAME_LEN).replace(/[-_]+$/g, '') || fallback;
}

/** Quote-aware shell argument splitter supporting `'...'`, `"..."`, and `\` escapes. */
export function splitShellArgs(input: string): string[] {
  const tokens: string[] = [];
  let current = '';
  let inSingle = false;
  let inDouble = false;
  let escaping = false;

  for (let i = 0; i < input.length; i += 1) {
    const ch = input[i];
    if (ch === undefined) continue;
    if (escaping) {
      current += ch;
      escaping = false;
      continue;
    }
    if (inSingle) {
      if (ch === "'") {
        inSingle = false;
      } else {
        current += ch;
      }
      continue;
    }
    if (inDouble) {
      if (ch === '"') {
        inDouble = false;
      } else if (ch === '\\') {
        escaping = true;
      } else {
        current += ch;
      }
      continue;
    }
    if (ch === '\\') {
      escaping = true;
    } else if (ch === "'") {
      inSingle = true;
    } else if (ch === '"') {
      inDouble = true;
    } else if (/\s/.test(ch)) {
      if (current.length > 0) {
        tokens.push(current);
        current = '';
      }
    } else {
      current += ch;
    }
  }
  if (current.length > 0) {
    tokens.push(current);
  }
  return tokens;
}

export function deriveNameFromUrl(rawUrl: string): string {
  try {
    const parsed = new URL(rawUrl);
    const parts = parsed.hostname
      .toLowerCase()
      .split('.')
      .filter(
        (p) =>
          p.length > 0 &&
          p !== 'com' &&
          p !== 'io' &&
          p !== 'dev' &&
          p !== 'app' &&
          p !== 'ai' &&
          p !== 'net' &&
          p !== 'org',
      );
    const meaningful = parts.find((p) => !HOST_NOISE_PREFIXES.has(p)) ?? parts[0] ?? 'remote-mcp';
    return sanitizeMcpServerName(meaningful, 'remote-mcp');
  } catch {
    return 'remote-mcp';
  }
}

export function deriveNameFromCommand(command: string, args: readonly string[]): string {
  const base = command.split(/[\\/]/).pop()?.toLowerCase() ?? command.toLowerCase();
  if (WRAPPER_COMMANDS.has(base)) {
    const pkg = args.find(
      (arg) => !arg.startsWith('-') && arg !== 'run' && arg !== 'exec' && arg !== 'dlx',
    );
    if (pkg) {
      const stripped = pkg
        .replace(/^@[^/]+\//, '')
        .replace(/@[^@]+$/, '')
        .replace(/^(mcp[-_]?server[-_]?|server[-_]?|mcp[-_]?)/i, '');
      return sanitizeMcpServerName(stripped || pkg, 'local-mcp');
    }
  }
  return sanitizeMcpServerName(base.replace(/^mcp[-_]?/, ''), 'local-mcp');
}

function defaultSpec(name: string, transport: McpTransportSpec, enabled = true): McpServerSpec {
  return {
    name,
    enabled,
    transport,
    exposure: 'bot',
    claim: null,
    instructions: null,
    allow_tools: [],
    deny_tools: [],
    mount_skills: true,
    allow_skills: [],
    deny_skills: [],
    pin_policy: 'warn',
    request_timeout_secs: null,
  };
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

function toStringRecord(value: unknown): Record<string, string> {
  if (!isRecord(value)) return {};
  const out: Record<string, string> = {};
  for (const [k, v] of Object.entries(value)) {
    if (typeof v === 'string') {
      out[k] = v;
    } else if (typeof v === 'number' || typeof v === 'boolean') {
      out[k] = String(v);
    }
  }
  return out;
}

function toStringArray(value: unknown): string[] {
  if (!Array.isArray(value)) return [];
  return value.filter((item): item is string => typeof item === 'string');
}

function parseStandardEntry(rawName: string, entry: Record<string, unknown>): ParsedMcpCandidate {
  const command = typeof entry.command === 'string' ? entry.command.trim() : '';
  const url =
    typeof entry.url === 'string'
      ? entry.url.trim()
      : typeof entry.serverUrl === 'string'
        ? entry.serverUrl.trim()
        : '';
  const disabled = entry.disabled === true;

  if (command && url) {
    throw new Error(`服务 "${rawName}" 不能同时包含 command 和 url`);
  }
  if (!command && !url) {
    throw new Error(`服务 "${rawName}" 需要提供 command 或 url`);
  }

  const name = sanitizeMcpServerName(rawName);
  const secrets: McpSecretUpdate = {};

  if (command) {
    const args = toStringArray(entry.args);
    const cwd = typeof entry.cwd === 'string' && entry.cwd.trim() ? entry.cwd.trim() : null;
    const { plain, secret } = splitPlainAndSecretMap(toStringRecord(entry.env));
    if (Object.keys(secret).length > 0) {
      secrets.secret_env = secret;
    }
    return {
      spec: defaultSpec(name, { kind: 'stdio', command, args, cwd, env: plain }, !disabled),
      secrets,
      secretKeys: Object.keys(secret),
      plainKeys: Object.keys(plain),
    };
  }

  const { plain, secret } = splitPlainAndSecretMap(toStringRecord(entry.headers));
  if (Object.keys(secret).length > 0) {
    secrets.secret_headers = secret;
  }
  return {
    spec: defaultSpec(
      name,
      { kind: 'http', url, headers: plain, oauth: null, allow_private_oauth_addresses: false },
      !disabled,
    ),
    secrets,
    secretKeys: Object.keys(secret),
    plainKeys: Object.keys(plain),
  };
}

function parseNativeSpec(item: Record<string, unknown>): ParsedMcpCandidate {
  const rawName = typeof item.name === 'string' ? item.name.trim() : '';
  if (!rawName) {
    throw new Error('servers[] 中的条目缺少 name 字段');
  }
  const transportRaw = isRecord(item.transport) ? item.transport : null;
  if (!transportRaw || (transportRaw.kind !== 'stdio' && transportRaw.kind !== 'http')) {
    throw new Error(`服务 "${rawName}" 缺少有效的 transport 定义`);
  }

  const secrets: McpSecretUpdate = {};
  let transport: McpTransportSpec;
  let secretKeys: string[] = [];
  let plainKeys: string[] = [];

  if (transportRaw.kind === 'stdio') {
    const command = typeof transportRaw.command === 'string' ? transportRaw.command.trim() : '';
    if (!command) throw new Error(`服务 "${rawName}" 缺少 stdio command`);
    const { plain, secret } = splitPlainAndSecretMap(toStringRecord(transportRaw.env));
    if (Object.keys(secret).length > 0) secrets.secret_env = secret;
    secretKeys = Object.keys(secret);
    plainKeys = Object.keys(plain);
    transport = {
      kind: 'stdio',
      command,
      args: toStringArray(transportRaw.args),
      cwd:
        typeof transportRaw.cwd === 'string' && transportRaw.cwd.trim()
          ? transportRaw.cwd.trim()
          : null,
      env: plain,
    };
  } else {
    const url = typeof transportRaw.url === 'string' ? transportRaw.url.trim() : '';
    if (!url) throw new Error(`服务 "${rawName}" 缺少 http url`);
    const { plain, secret } = splitPlainAndSecretMap(toStringRecord(transportRaw.headers));
    if (Object.keys(secret).length > 0) secrets.secret_headers = secret;
    secretKeys = Object.keys(secret);
    plainKeys = Object.keys(plain);
    transport = {
      kind: 'http',
      url,
      headers: plain,
      oauth: isRecord(transportRaw.oauth) ? transportRaw.oauth : null,
      allow_private_oauth_addresses: transportRaw.allow_private_oauth_addresses === true,
    };
  }

  const exposure: AgentExposure =
    item.exposure === 'both' || item.exposure === 'foreground' ? item.exposure : 'bot';
  const pinPolicy: McpPinPolicy =
    item.pin_policy === 'strict' || item.pin_policy === 'off' ? item.pin_policy : 'warn';

  return {
    spec: {
      name: sanitizeMcpServerName(rawName),
      enabled: item.enabled !== false,
      transport,
      exposure,
      claim: typeof item.claim === 'string' ? item.claim : null,
      instructions: typeof item.instructions === 'string' ? item.instructions : null,
      allow_tools: toStringArray(item.allow_tools),
      deny_tools: toStringArray(item.deny_tools),
      mount_skills: item.mount_skills !== false,
      allow_skills: toStringArray(item.allow_skills),
      deny_skills: toStringArray(item.deny_skills),
      pin_policy: pinPolicy,
      request_timeout_secs:
        typeof item.request_timeout_secs === 'number' && item.request_timeout_secs > 0
          ? Math.floor(item.request_timeout_secs)
          : null,
    },
    secrets,
    secretKeys,
    plainKeys,
  };
}

function tryParseJson(trimmed: string): unknown | null {
  try {
    return JSON.parse(trimmed);
  } catch {
    // Allow pasting a single `"github": { "command": ... }` snippet copied from mcpServers.
    if (/^"[^"]+"\s*:\s*\{/.test(trimmed)) {
      try {
        return JSON.parse(`{${trimmed.replace(/,\s*$/, '')}}`);
      } catch {
        return null;
      }
    }
    return null;
  }
}

/**
 * Smart zero-friction parser accepting:
 * 1. Claude Desktop / Cursor `{ "mcpServers": { ... } }` JSON (single or batch)
 * 2. O-Machine native `{ "servers": [ ... ] }` JSON
 * 3. Bare `{ "name": { "command" | "url" } }` or `{ "command" | "url" }` JSON snippets
 * 4. Remote Streamable HTTP URL (`https://...` or `http://...`)
 * 5. Single-line stdio shell command (with optional leading `KEY=VALUE` env assignments)
 */
export function parseQuickAddInput(raw: string): QuickAddParseResult {
  const trimmed = raw.trim();
  if (!trimmed) {
    return { ok: false, error: '' };
  }

  // 1. JSON formats
  if (trimmed.startsWith('{') || trimmed.startsWith('"')) {
    const parsed = tryParseJson(trimmed);
    if (!parsed || !isRecord(parsed)) {
      return { ok: false, error: 'JSON 格式不完整，请检查引号或逗号' };
    }

    try {
      if (isRecord(parsed.mcpServers)) {
        const entries = Object.entries(parsed.mcpServers);
        if (entries.length === 0) {
          return { ok: false, error: 'mcpServers 中没有服务定义' };
        }
        const items = entries.map(([name, val]) => {
          if (!isRecord(val)) throw new Error(`mcpServers["${name}"] 必须是对象`);
          return parseStandardEntry(name, val);
        });
        return { ok: true, sourceKind: 'mcp_servers_json', items };
      }

      if (Array.isArray(parsed.servers)) {
        if (parsed.servers.length === 0) {
          return { ok: false, error: 'servers 列表为空' };
        }
        const items = parsed.servers.map((val) => {
          if (!isRecord(val)) throw new Error('servers[] 中的条目必须是对象');
          return parseNativeSpec(val);
        });
        return { ok: true, sourceKind: 'native_json', items };
      }

      // Single bare standard entry `{ "command": ..., "args": [...] }` or `{ "url": ... }`
      if (
        typeof parsed.command === 'string' ||
        typeof parsed.url === 'string' ||
        typeof parsed.serverUrl === 'string'
      ) {
        const fallbackName =
          typeof parsed.url === 'string'
            ? deriveNameFromUrl(parsed.url)
            : typeof parsed.serverUrl === 'string'
              ? deriveNameFromUrl(parsed.serverUrl)
              : deriveNameFromCommand(String(parsed.command), toStringArray(parsed.args));
        return {
          ok: true,
          sourceKind: 'mcp_servers_json',
          items: [parseStandardEntry(fallbackName, parsed)],
        };
      }

      // Map of `{ "<serverName>": { command | url } }`
      const mapEntries = Object.entries(parsed).filter(([, val]) => isRecord(val));
      if (mapEntries.length > 0) {
        const items = mapEntries.map(([name, val]) =>
          parseStandardEntry(name, val as Record<string, unknown>),
        );
        return { ok: true, sourceKind: 'mcp_servers_json', items };
      }

      return { ok: false, error: '未识别到 mcpServers、servers、command 或 url 字段' };
    } catch (err) {
      return { ok: false, error: err instanceof Error ? err.message : '配置解析失败' };
    }
  }

  // 2. Direct Streamable HTTP URL
  if (/^https?:\/\/\S+$/i.test(trimmed)) {
    try {
      const parsed = new URL(trimmed);
      if (!parsed.hostname) {
        return { ok: false, error: '请输入完整的 http:// 或 https:// 地址' };
      }
      const name = deriveNameFromUrl(trimmed);
      return {
        ok: true,
        sourceKind: 'http_url',
        items: [
          {
            spec: defaultSpec(name, {
              kind: 'http',
              url: trimmed,
              headers: {},
              oauth: null,
              allow_private_oauth_addresses: false,
            }),
            secrets: {},
            secretKeys: [],
            plainKeys: [],
          },
        ],
      };
    } catch {
      return { ok: false, error: 'URL 格式无效' };
    }
  }

  // 3. Single-line stdio shell command (ignoring multi-line plain prose)
  if (trimmed.includes('\n')) {
    return { ok: false, error: '多行文本请使用 JSON 配置，或输入单行启动命令 / HTTP 地址' };
  }

  const tokens = splitShellArgs(trimmed);
  const inlineEnv: Record<string, string> = {};
  let cmdIndex = 0;
  while (cmdIndex < tokens.length) {
    const tok = tokens[cmdIndex];
    if (!tok) break;
    const match = ENV_ASSIGN_REGEX.exec(tok);
    if (!match?.[1]) break;
    inlineEnv[match[1]] = match[2] ?? '';
    cmdIndex += 1;
  }

  const command = tokens[cmdIndex];
  if (!command) {
    return { ok: false, error: '请输入启动命令，例如 npx -y @modelcontextprotocol/server-github' };
  }
  const args = tokens.slice(cmdIndex + 1);
  const name = deriveNameFromCommand(command, args);
  const { plain, secret } = splitPlainAndSecretMap(inlineEnv);
  const secrets: McpSecretUpdate = Object.keys(secret).length > 0 ? { secret_env: secret } : {};

  return {
    ok: true,
    sourceKind: 'stdio_command',
    items: [
      {
        spec: defaultSpec(name, {
          kind: 'stdio',
          command,
          args,
          cwd: null,
          env: plain,
        }),
        secrets,
        secretKeys: Object.keys(secret),
        plainKeys: Object.keys(plain),
      },
    ],
  };
}
