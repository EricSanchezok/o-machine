import { cn } from '@/design/cn';
import { KeyIcon, LockIcon, PlusIcon } from '@/design/icons';
import { Button, InlineConfirm, Input } from '@/design/primitives';
import {
  type KvEntryDraft,
  McpKvRowList,
  makeKvDraftRow,
} from '@/features/extensions/views/mcp/McpKvEditor';
import { McpPolicyFields } from '@/features/extensions/views/mcp/McpPolicyFields';
import { splitShellArgs } from '@/features/extensions/views/mcp/parseQuickAdd';
import {
  type AgentExposure,
  hasSecretUpdate,
  type McpPinPolicy,
  type McpSecretUpdate,
  type McpServerDetail,
} from '@/features/extensions/views/mcp/types';

export interface McpConfigDraft {
  target: string;
  cwd: string;
  plainRows: KvEntryDraft[];
  newSecretRows: KvEntryDraft[];
  removedSecrets: string[];
  exposure: AgentExposure;
  pinPolicy: McpPinPolicy;
  mountSkills: boolean;
  timeoutSecs: string;
}

function quoteShellToken(token: string): string {
  if (token.length === 0) return '""';
  if (!/[\s"'\\]/.test(token)) return token;
  return `"${token.replace(/\\/g, '\\\\').replace(/"/g, '\\"')}"`;
}

function sameStringRecord(
  a: Readonly<Record<string, string>>,
  b: Readonly<Record<string, string>>,
): boolean {
  const keysA = Object.keys(a);
  const keysB = Object.keys(b);
  if (keysA.length !== keysB.length) return false;
  return keysA.every((k) => a[k] === b[k]);
}

export function hydrateMcpConfigDraft(detail: McpServerDetail): McpConfigDraft {
  const { spec } = detail;
  if (spec.transport.kind === 'http') {
    return {
      target: spec.transport.url,
      cwd: '',
      plainRows: Object.entries(spec.transport.headers ?? {}).map(([k, v]) =>
        makeKvDraftRow(k, v, false),
      ),
      newSecretRows: [],
      removedSecrets: [],
      exposure: spec.exposure,
      pinPolicy: spec.pin_policy,
      mountSkills: spec.mount_skills,
      timeoutSecs: spec.request_timeout_secs ? String(spec.request_timeout_secs) : '',
    };
  }
  const tokens = [spec.transport.command, ...(spec.transport.args ?? [])].map(quoteShellToken);
  return {
    target: tokens.join(' '),
    cwd: spec.transport.cwd ?? '',
    plainRows: Object.entries(spec.transport.env ?? {}).map(([k, v]) =>
      makeKvDraftRow(k, v, false),
    ),
    newSecretRows: [],
    removedSecrets: [],
    exposure: spec.exposure,
    pinPolicy: spec.pin_policy,
    mountSkills: spec.mount_skills,
    timeoutSecs: spec.request_timeout_secs ? String(spec.request_timeout_secs) : '',
  };
}

export function buildMcpConfigPatch(
  detail: McpServerDetail,
  draft: McpConfigDraft,
): { ok: true; payload: Record<string, unknown> } | { ok: false; error: string } {
  const { spec } = detail;
  const isHttp = spec.transport.kind === 'http';
  const origPlain =
    spec.transport.kind === 'http' ? (spec.transport.headers ?? {}) : (spec.transport.env ?? {});
  const nextPlain: Record<string, string> = {};
  const nextSecrets: Record<string, string> = {};

  for (const row of draft.plainRows) {
    const k = row.key.trim();
    if (!k) continue;
    if (row.secret) {
      nextSecrets[k] = row.value;
    } else {
      nextPlain[k] = row.value;
    }
  }
  for (const row of draft.newSecretRows) {
    const k = row.key.trim();
    if (!k || !row.value) continue;
    nextSecrets[k] = row.value;
  }

  const unsetPlain = Object.keys(origPlain).filter((k) => !(k in nextPlain));
  const secrets: McpSecretUpdate = {};
  if (isHttp) {
    if (Object.keys(nextSecrets).length > 0) secrets.secret_headers = nextSecrets;
    if (draft.removedSecrets.length > 0) secrets.unset_secret_headers = draft.removedSecrets;
  } else {
    if (Object.keys(nextSecrets).length > 0) secrets.secret_env = nextSecrets;
    if (draft.removedSecrets.length > 0) secrets.unset_secret_env = draft.removedSecrets;
  }

  const parsedTimeout = Number.parseInt(draft.timeoutSecs.trim(), 10);
  const nextTimeout =
    draft.timeoutSecs.trim() === ''
      ? null
      : Number.isFinite(parsedTimeout) && parsedTimeout > 0
        ? parsedTimeout
        : null;

  let transportPatch: Record<string, unknown> | null = null;
  if (spec.transport.kind === 'http') {
    const nextUrl = draft.target.trim();
    const changed =
      nextUrl !== spec.transport.url ||
      unsetPlain.length > 0 ||
      !sameStringRecord(origPlain, nextPlain);
    if (changed) {
      transportPatch = {
        kind: 'http',
        url: nextUrl,
        headers: nextPlain,
        unset_headers: unsetPlain,
      };
    }
  } else {
    const tokens = splitShellArgs(draft.target.trim());
    const command = tokens[0] ?? '';
    if (!command) {
      return { ok: false, error: '启动命令不能为空' };
    }
    const nextArgs = tokens.slice(1);
    const prevArgs = spec.transport.args ?? [];
    const nextCwd = draft.cwd.trim() || null;
    const prevCwd = spec.transport.cwd ?? null;
    const argsChanged =
      nextArgs.length !== prevArgs.length || nextArgs.some((arg, i) => arg !== prevArgs[i]);
    const changed =
      command !== spec.transport.command ||
      argsChanged ||
      nextCwd !== prevCwd ||
      unsetPlain.length > 0 ||
      !sameStringRecord(origPlain, nextPlain);
    if (changed) {
      transportPatch = {
        kind: 'stdio',
        command,
        args: nextArgs,
        cwd: nextCwd,
        env: nextPlain,
        unset_env: unsetPlain,
      };
    }
  }

  const payload: Record<string, unknown> = {
    name: spec.name,
    exposure: draft.exposure,
    pin_policy: draft.pinPolicy,
    mount_skills: draft.mountSkills,
    request_timeout_secs: nextTimeout,
  };
  if (transportPatch !== null) {
    payload.transport = transportPatch;
  }
  if (hasSecretUpdate(secrets)) {
    payload.secrets = secrets;
  }
  return { ok: true, payload };
}

export interface McpServerConfigTabProps {
  detail: McpServerDetail;
  draft: McpConfigDraft;
  onPatchDraft: (patch: Partial<McpConfigDraft>) => void;
  busyAction: boolean;
  onOpenAuth: (serverName: string) => void;
  onRevokeAuth: () => Promise<void>;
}

export function McpServerConfigTab({
  detail,
  draft,
  onPatchDraft,
  busyAction,
  onOpenAuth,
  onRevokeAuth,
}: McpServerConfigTabProps) {
  const { summary } = detail;
  const isHttp = detail.spec.transport.kind === 'http';
  const existingSecretKeys = isHttp
    ? (detail.secret_header_keys ?? [])
    : (detail.secret_env_keys ?? []);

  function toggleRemovedSecret(key: string) {
    const exists = draft.removedSecrets.includes(key);
    onPatchDraft({
      removedSecrets: exists
        ? draft.removedSecrets.filter((item) => item !== key)
        : [...draft.removedSecrets, key],
    });
  }

  return (
    <div className="space-y-4">
      <div className="space-y-1.5">
        <label htmlFor="mcp-edit-target" className="block text-xs font-medium text-secondary">
          {isHttp ? '服务地址' : '启动命令'}
        </label>
        <Input
          id="mcp-edit-target"
          value={draft.target}
          onChange={(ev) => onPatchDraft({ target: ev.target.value })}
          className="font-mono text-xs"
        />
      </div>

      {!isHttp ? (
        <div className="space-y-1.5">
          <label htmlFor="mcp-edit-cwd" className="block text-xs font-medium text-secondary">
            工作目录
          </label>
          <Input
            id="mcp-edit-cwd"
            value={draft.cwd}
            onChange={(ev) => onPatchDraft({ cwd: ev.target.value })}
            placeholder="默认工作区"
            className="font-mono text-xs"
          />
        </div>
      ) : null}

      {/* Existing vaulted secret keys */}
      {existingSecretKeys.length > 0 ? (
        <div className="space-y-2">
          <span className="block text-xs font-medium text-secondary">
            已存保险库{isHttp ? '请求头' : '密钥'}
          </span>
          <div className="flex flex-wrap gap-1.5">
            {existingSecretKeys.map((key) => {
              const markedRemove = draft.removedSecrets.includes(key);
              return (
                <button
                  key={key}
                  type="button"
                  onClick={() => toggleRemovedSecret(key)}
                  className={cn(
                    'inline-flex cursor-pointer items-center gap-1.5 rounded-pill px-2.5 py-1 font-mono text-2xs outline-none transition-colors',
                    markedRemove
                      ? 'bg-err-wash text-err line-through'
                      : 'bg-ok-wash text-ok hover:bg-wash-hover',
                  )}
                  title={markedRemove ? '点击撤销移除' : '点击标记移除'}
                >
                  <LockIcon className="h-3 w-3" />
                  <span>{key}</span>
                </button>
              );
            })}
          </div>
        </div>
      ) : null}

      {/* Plain + new/replacement secret key-value rows */}
      <div className="space-y-2">
        <div className="flex items-center justify-between">
          <span className="text-xs font-medium text-secondary">
            {isHttp ? '请求头' : '环境变量'}
          </span>
          <div className="flex items-center gap-1">
            <Button
              type="button"
              size="sm"
              variant="ghost"
              onClick={() =>
                onPatchDraft({ plainRows: [...draft.plainRows, makeKvDraftRow('', '', false)] })
              }
            >
              <PlusIcon className="h-3 w-3" />
              <span>添加项</span>
            </Button>
            <Button
              type="button"
              size="sm"
              variant="ghost"
              onClick={() =>
                onPatchDraft({
                  newSecretRows: [...draft.newSecretRows, makeKvDraftRow('', '', true)],
                })
              }
            >
              <LockIcon className="h-3 w-3" />
              <span>写入密钥</span>
            </Button>
          </div>
        </div>

        <McpKvRowList
          rows={draft.plainRows}
          onChange={(plainRows) => onPatchDraft({ plainRows })}
          keyPlaceholder="名称"
          valuePlaceholder="值"
          secretPlaceholder="将转入加密保险库"
        />

        <McpKvRowList
          rows={draft.newSecretRows}
          onChange={(newSecretRows) => onPatchDraft({ newSecretRows })}
          keyPlaceholder={isHttp ? 'Authorization' : 'API_KEY'}
          secretPlaceholder="新密钥（仅写入保险库）"
          secretOnly
        />
      </div>

      {/* Policy controls */}
      <div className="rounded-md bg-wash p-3.5">
        <McpPolicyFields
          exposure={draft.exposure}
          onExposureChange={(exposure) => onPatchDraft({ exposure })}
          pinPolicy={draft.pinPolicy}
          onPinPolicyChange={(pinPolicy) => onPatchDraft({ pinPolicy })}
          mountSkills={draft.mountSkills}
          onMountSkillsChange={(mountSkills) => onPatchDraft({ mountSkills })}
          timeoutSecs={draft.timeoutSecs}
          onTimeoutSecsChange={(timeoutSecs) => onPatchDraft({ timeoutSecs })}
          timeoutInputId="mcp-edit-timeout"
        />
      </div>

      {/* OAuth credential lifecycle for HTTP servers */}
      {isHttp ? (
        <div className="homie-row-luminous flex items-center justify-between gap-3 rounded-md px-3.5 py-2.5">
          <div className="flex items-center gap-2 text-xs text-secondary">
            <KeyIcon className="h-3.5 w-3.5 text-muted" />
            <span>{summary.has_oauth_tokens ? '已授权 OAuth 令牌' : 'OAuth 2.1 授权'}</span>
          </div>
          <div className="flex items-center gap-1.5">
            <Button size="sm" variant="soft" onClick={() => onOpenAuth(summary.name)}>
              {summary.has_oauth_tokens ? '重新授权' : '发起授权'}
            </Button>
            {summary.has_oauth_tokens ? (
              <InlineConfirm
                resetKey={summary.name}
                confirmLabel="确认撤销"
                busyLabel="撤销中…"
                busy={busyAction}
                onConfirm={onRevokeAuth}
                trigger={(arm) => (
                  <Button
                    size="sm"
                    variant="ghost"
                    disabled={busyAction}
                    onClick={arm}
                    className="text-err hover:bg-err-wash hover:text-err"
                  >
                    撤销
                  </Button>
                )}
              />
            ) : null}
          </div>
        </div>
      ) : null}
    </div>
  );
}
