import { motion } from 'motion/react';
import { type FormEvent, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';
import { ArrowRightIcon, DirectConnectIcon, PairIcon } from '@/design/icons';
import { SPRING_SNAPPY } from '@/design/motion';
import { Button, Disclosure, Input, Switch } from '@/design/primitives';

export interface MachineConnectFormProps {
  onSuccess?: () => void;
}

/**
 * Reusable zero-fluff pairing (`om://p/...`) & direct-connect form shared by
 * `MachinesView` (Add Host dialog) and `ChatView` (first-run unpaired onboarding).
 */
export function MachineConnectForm({ onSuccess }: MachineConnectFormProps) {
  const pairMachine = useHomieStore((s) => s.pairMachine);
  const connectDirect = useHomieStore((s) => s.connectDirect);

  const [mode, setMode] = useState<'pair' | 'direct'>('pair');
  const [label, setLabel] = useState('');
  const [pairingUri, setPairingUri] = useState('');
  const [endpoint, setEndpoint] = useState('');
  const [token, setToken] = useState('');
  const [allowInsecureHttp, setAllowInsecureHttp] = useState(false);
  const [busy, setBusy] = useState(false);

  async function handleSubmit(ev: FormEvent) {
    ev.preventDefault();
    if (busy) return;

    const customLabel = label.trim() || null;

    if (mode === 'pair') {
      const uri = pairingUri.trim();
      if (!uri) return;
      setBusy(true);
      try {
        await pairMachine({
          pairingUri: uri,
          machineName: null,
          label: customLabel,
          deviceLabel: 'Homie',
          allowInsecureHttp,
        });
        setLabel('');
        setPairingUri('');
        setAllowInsecureHttp(false);
        toast.success('已添加主机');
        onSuccess?.();
      } catch (err) {
        toast.error(formatBridgeError(err));
      } finally {
        setBusy(false);
      }
      return;
    }

    const ep = endpoint.trim();
    const tok = token.trim();
    if (!ep || !tok) return;
    setBusy(true);
    try {
      await connectDirect({
        endpoint: ep,
        token: tok,
        machineName: null,
        label: customLabel,
        allowInsecureHttp,
      });
      setLabel('');
      setEndpoint('');
      setToken('');
      setAllowInsecureHttp(false);
      toast.success('已添加主机');
      onSuccess?.();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setBusy(false);
    }
  }

  return (
    <form onSubmit={handleSubmit} className="space-y-2.5">
      <Input
        value={label}
        onChange={(ev) => setLabel(ev.target.value)}
        placeholder="主机名称（选填）"
        autoComplete="off"
        maxLength={64}
        disabled={busy}
        className="h-8 text-xs"
      />

      {mode === 'pair' ? (
        <div className="flex items-center gap-1.5">
          <Input
            value={pairingUri}
            onChange={(ev) => {
              setPairingUri(ev.target.value);
              setAllowInsecureHttp(false);
            }}
            placeholder="粘贴配对码"
            type="password"
            autoComplete="off"
            disabled={busy}
            className="h-8 rounded-pill font-mono text-xs"
          />
          <motion.button
            type="submit"
            disabled={busy || !pairingUri.trim()}
            whileTap={{ scale: 0.92 }}
            transition={SPRING_SNAPPY}
            aria-label="配对"
            className="homie-tactile-accent flex h-8 w-8 shrink-0 cursor-pointer items-center justify-center rounded-pill text-accent-fg transition-opacity disabled:pointer-events-none disabled:opacity-40"
          >
            <ArrowRightIcon className="h-3.5 w-3.5" />
          </motion.button>
        </div>
      ) : (
        <div className="space-y-2">
          <Input
            value={endpoint}
            onChange={(ev) => {
              setEndpoint(ev.target.value);
              setAllowInsecureHttp(false);
            }}
            placeholder="主机地址"
            autoComplete="off"
            disabled={busy}
            className="h-8 font-mono text-xs"
          />
          <Input
            type="password"
            value={token}
            onChange={(ev) => setToken(ev.target.value)}
            placeholder="访问令牌"
            autoComplete="off"
            disabled={busy}
            className="h-8 font-mono text-xs"
          />
          <div className="flex justify-end pt-0.5">
            <Button
              type="submit"
              variant="primary"
              size="sm"
              disabled={busy || !endpoint.trim() || !token.trim()}
            >
              连接
            </Button>
          </div>
        </div>
      )}

      <div className="flex items-center justify-between px-0.5">
        <button
          type="button"
          disabled={busy}
          onClick={() => {
            setMode(mode === 'pair' ? 'direct' : 'pair');
            setAllowInsecureHttp(false);
          }}
          className="inline-flex cursor-pointer items-center gap-1.5 text-2xs text-muted transition-colors hover:text-primary"
        >
          {mode === 'pair' ? (
            <>
              <DirectConnectIcon className="h-3 w-3" />
              <span>用访问令牌连接</span>
            </>
          ) : (
            <>
              <PairIcon className="h-3 w-3" />
              <span>配对码</span>
            </>
          )}
        </button>
      </div>
      <Disclosure
        key={mode}
        title={allowInsecureHttp ? '连接选项 · 已允许明文 HTTP' : '更多连接选项'}
      >
        <div className="flex items-center justify-between gap-3 rounded-md bg-wash p-3 text-xs">
          <span>允许明文 HTTP</span>
          <Switch
            label="允许明文 HTTP"
            checked={allowInsecureHttp}
            onCheckedChange={setAllowInsecureHttp}
          />
        </div>
      </Disclosure>
      {allowInsecureHttp ? (
        <p className="text-xs text-warn">
          连接可能未加密，令牌与消息可能被其他人读取。请只在可信网络使用。
        </p>
      ) : null}
    </form>
  );
}
