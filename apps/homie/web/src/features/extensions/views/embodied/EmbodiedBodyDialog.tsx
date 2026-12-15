import { useEffect, useMemo, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { CheckCircleIcon, CopyIcon } from '@/design/icons';
import {
  Button,
  Dialog,
  Input,
  SegmentedTabs,
  Select,
  type SelectOption,
  Switch,
  Textarea,
} from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  type BodySummary,
  type BodyTokenCreateResponse,
  type BodyTransportSpec,
  CEREBELLUM_BRAIN_ONLY,
  CEREBELLUM_FOLLOW_DEFAULT,
  type CerebellumSummary,
  type EmbodiedStatusReport,
  formatWsUrl,
  resolveCerebellumDisplayName,
} from '@/features/extensions/views/embodied/types';

export interface EmbodiedBodyDialogProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  namespace: string;
  status: EmbodiedStatusReport | null;
  cerebellums: CerebellumSummary[];
  onCreated: () => void;
}

const BODY_ID_RE = /^[a-zA-Z0-9._-]{1,64}$/;

export function EmbodiedBodyDialog({
  open,
  onOpenChange,
  namespace,
  status,
  cerebellums,
  onCreated,
}: EmbodiedBodyDialogProps) {
  const [bodyId, setBodyId] = useState('');
  const [displayName, setDisplayName] = useState('');
  const [transportKind, setTransportKind] = useState<BodyTransportSpec['kind']>('reverse_ws');
  const [stdioCommand, setStdioCommand] = useState('');
  const [stdioArgs, setStdioArgs] = useState('');
  const [stdioCwd, setStdioCwd] = useState('');
  const [forwardWsUrl, setForwardWsUrl] = useState('');
  const [cerebellumBinding, setCerebellumBinding] = useState(CEREBELLUM_FOLLOW_DEFAULT);
  const [autoMintToken, setAutoMintToken] = useState(true);
  const [saving, setSaving] = useState(false);

  // Phase 2: One-time Reverse-WS token handoff after creation
  const [handoff, setHandoff] = useState<BodyTokenCreateResponse | null>(null);

  useEffect(() => {
    if (!open) return;
    setBodyId('');
    setDisplayName('');
    setTransportKind('reverse_ws');
    setStdioCommand('');
    setStdioArgs('');
    setStdioCwd('');
    setForwardWsUrl('');
    setCerebellumBinding(CEREBELLUM_FOLLOW_DEFAULT);
    setAutoMintToken(true);
    setHandoff(null);
  }, [open]);

  const cerebellumOptions = useMemo<SelectOption[]>(
    () => [
      { value: CEREBELLUM_FOLLOW_DEFAULT, label: '跟随模式默认' },
      ...cerebellums.map((c) => ({
        value: c.spec.id,
        label: resolveCerebellumDisplayName(c),
        description: c.spec.model ?? undefined,
      })),
      { value: CEREBELLUM_BRAIN_ONLY, label: '仅大脑模式' },
    ],
    [cerebellums],
  );

  async function copyText(text: string, label: string) {
    try {
      await navigator.clipboard.writeText(text);
      toast.success(`已复制${label}`);
    } catch {
      toast.error('复制失败');
    }
  }

  async function handleSubmit() {
    const id = bodyId.trim();
    if (!BODY_ID_RE.test(id)) {
      toast.error('身体 ID 仅支持 1–64 位字母、数字、点、横线或下划线');
      return;
    }

    let transport: BodyTransportSpec;
    if (transportKind === 'reverse_ws') {
      transport = { kind: 'reverse_ws' };
    } else if (transportKind === 'forward_ws') {
      if (!forwardWsUrl.trim()) {
        toast.error('请填写目标 WebSocket 地址');
        return;
      }
      transport = { kind: 'forward_ws', url: forwardWsUrl.trim() };
    } else {
      if (!stdioCommand.trim()) {
        toast.error('请填写可执行命令');
        return;
      }
      const args = stdioArgs
        .split('\n')
        .map((line) => line.trim())
        .filter((line) => line.length > 0);
      const cwd = stdioCwd.trim();
      transport = {
        kind: 'stdio',
        command: stdioCommand.trim(),
        ...(args.length > 0 ? { args } : {}),
        ...(cwd.length > 0 ? { cwd } : {}),
      };
    }

    const payload: Record<string, unknown> = {
      body_id: id,
      transport,
      enabled: true,
    };
    if (displayName.trim()) {
      payload.display_name = displayName.trim();
    }
    if (cerebellumBinding === CEREBELLUM_BRAIN_ONLY) {
      payload.cerebellum_disabled = true;
    } else if (cerebellumBinding !== CEREBELLUM_FOLLOW_DEFAULT) {
      payload.default_cerebellum_id = cerebellumBinding;
    }

    setSaving(true);
    try {
      await callExtensionJson<BodySummary>(namespace, 'body.upsert', payload);
      onCreated();

      if (transportKind === 'reverse_ws' && autoMintToken) {
        const token = await callExtensionJson<BodyTokenCreateResponse>(
          namespace,
          'body.token_create',
          { body_id: id },
        );
        setHandoff(token);
        onCreated();
      } else {
        toast.success(`已添加身体 ${id}`);
        onOpenChange(false);
      }
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSaving(false);
    }
  }

  const resolvedWsUrl = handoff?.ws_url ?? formatWsUrl(status?.ws_listen_addr);

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title={handoff ? `已添加「${handoff.body_id}」` : '添加具身身体'}
      description={handoff ? '请复制连接凭证，关闭后不再展示明文 Token' : undefined}
      footer={
        handoff ? (
          <Button size="sm" variant="primary" onClick={() => onOpenChange(false)}>
            完成
          </Button>
        ) : (
          <>
            <Button size="sm" variant="ghost" onClick={() => onOpenChange(false)}>
              取消
            </Button>
            <Button
              size="sm"
              variant="primary"
              disabled={saving || !bodyId.trim()}
              onClick={() => void handleSubmit()}
            >
              {saving ? '添加中…' : '添加'}
            </Button>
          </>
        )
      }
    >
      {handoff ? (
        <div className="space-y-3.5">
          <div className="flex items-center gap-2 rounded-md bg-ok-wash px-3.5 py-2.5 text-xs text-ok">
            <CheckCircleIcon className="h-4 w-4 shrink-0" />
            <span>身体已注册并签发反向 WS 凭证，可直接启动外部适配器接入。</span>
          </div>

          {resolvedWsUrl ? (
            <div className="space-y-1">
              <span className="text-2xs font-medium text-secondary">反向 WS 地址</span>
              <div className="flex items-center gap-2 rounded-sm bg-wash px-3 py-2">
                <code className="min-w-0 flex-1 select-all truncate font-mono text-2xs text-primary">
                  {resolvedWsUrl}
                </code>
                <Button
                  size="sm"
                  variant="soft"
                  onClick={() => void copyText(resolvedWsUrl, ' WS 地址')}
                >
                  <CopyIcon className="h-3 w-3" />
                  <span>复制</span>
                </Button>
              </div>
            </div>
          ) : null}

          <div className="space-y-1">
            <span className="text-2xs font-medium text-secondary">Bearer Token（仅显示一次）</span>
            <div className="flex items-center gap-2 rounded-sm bg-wash px-3 py-2">
              <code className="min-w-0 flex-1 select-all truncate font-mono text-2xs text-primary">
                {handoff.bearer_token}
              </code>
              <Button
                size="sm"
                variant="primary"
                onClick={() => void copyText(handoff.bearer_token, ' Token')}
              >
                <CopyIcon className="h-3 w-3" />
                <span>复制</span>
              </Button>
            </div>
          </div>
        </div>
      ) : (
        <div className="space-y-3.5">
          <div className="grid grid-cols-2 gap-2.5">
            <div className="space-y-1">
              <label htmlFor="add-body-id" className="text-2xs font-medium text-secondary">
                身体 ID
              </label>
              <Input
                id="add-body-id"
                value={bodyId}
                placeholder="minecraft"
                onChange={(ev) => setBodyId(ev.target.value)}
              />
            </div>
            <div className="space-y-1">
              <label htmlFor="add-body-name" className="text-2xs font-medium text-secondary">
                显示名称（可选）
              </label>
              <Input
                id="add-body-name"
                value={displayName}
                placeholder="Minecraft 生存服"
                onChange={(ev) => setDisplayName(ev.target.value)}
              />
            </div>
          </div>

          <div className="space-y-2">
            <span className="block text-2xs font-medium text-secondary">连接方式</span>
            <SegmentedTabs
              value={transportKind}
              onValueChange={setTransportKind}
              options={[
                { value: 'reverse_ws', label: '反向 WS' },
                { value: 'stdio', label: '本地子进程' },
                { value: 'forward_ws', label: '正向 WS' },
              ]}
            />
          </div>

          {transportKind === 'reverse_ws' ? (
            <div className="flex items-center justify-between gap-3 rounded-sm bg-wash px-3 py-2.5">
              <span className="text-xs text-primary">创建后自动生成连接 Token</span>
              <Switch
                checked={autoMintToken}
                label="创建后自动生成连接 Token"
                onCheckedChange={setAutoMintToken}
              />
            </div>
          ) : transportKind === 'forward_ws' ? (
            <div className="space-y-1">
              <label htmlFor="add-body-url" className="text-2xs font-medium text-secondary">
                目标 WebSocket 地址
              </label>
              <Input
                id="add-body-url"
                value={forwardWsUrl}
                placeholder="ws://192.168.1.20:8765/body"
                onChange={(ev) => setForwardWsUrl(ev.target.value)}
              />
            </div>
          ) : (
            <div className="space-y-2.5">
              <div className="space-y-1">
                <label htmlFor="add-body-cmd" className="text-2xs font-medium text-secondary">
                  可执行命令
                </label>
                <Input
                  id="add-body-cmd"
                  value={stdioCommand}
                  placeholder="python3"
                  onChange={(ev) => setStdioCommand(ev.target.value)}
                />
              </div>
              <div className="space-y-1">
                <label htmlFor="add-body-args" className="text-2xs font-medium text-secondary">
                  启动参数（每行一项）
                </label>
                <Textarea
                  id="add-body-args"
                  rows={2}
                  value={stdioArgs}
                  placeholder={'-m\nminecraft_body_adapter'}
                  onChange={(ev) => setStdioArgs(ev.target.value)}
                />
              </div>
              <div className="space-y-1">
                <label htmlFor="add-body-cwd" className="text-2xs font-medium text-secondary">
                  工作目录（可选）
                </label>
                <Input
                  id="add-body-cwd"
                  value={stdioCwd}
                  placeholder="/path/to/adapter"
                  onChange={(ev) => setStdioCwd(ev.target.value)}
                />
              </div>
            </div>
          )}

          <div className="space-y-1">
            <span className="block text-2xs font-medium text-secondary">默认小脑</span>
            <Select
              value={cerebellumBinding}
              onValueChange={setCerebellumBinding}
              options={cerebellumOptions}
              label="默认小脑"
              className="w-full"
            />
          </div>
        </div>
      )}
    </Dialog>
  );
}
