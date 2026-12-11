import { motion } from 'motion/react';
import { type FormEvent, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';
import { ArrowRightIcon, DirectConnectIcon, PairIcon } from '@/design/icons';
import { SPRING_SNAPPY } from '@/design/motion';
import { Button, Input, Switch } from '@/design/primitives';

export interface MachineConnectFormProps {
  onSuccess?: () => void;
  showLabelField?: boolean;
}

/**
 * Reusable zero-fluff pairing (`om://p/...`) & direct-connect form shared by
 * `MachinesView` (Add Host dialog) and `ChatView` (first-run unpaired onboarding).
 */
export function MachineConnectForm({ onSuccess, showLabelField = true }: MachineConnectFormProps) {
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
      {showLabelField ? (
        <Input
          value={label}
          onChange={(ev) => setLabel(ev.target.value)}
          placeholder="名称（可选，留空显示 IP）"
          autoComplete="off"
          maxLength={64}
          disabled={busy}
          className="h-8 text-xs"
        />
      ) : null}

      {mode === 'pair' ? (
        <div className="flex items-center gap-1.5">
          <Input
            value={pairingUri}
            onChange={(ev) => setPairingUri(ev.target.value)}
            placeholder="om://p/..."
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
            onChange={(ev) => setEndpoint(ev.target.value)}
            placeholder="https://host:8443"
            autoComplete="off"
            disabled={busy}
            className="h-8 font-mono text-xs"
          />
          <Input
            type="password"
            value={token}
            onChange={(ev) => setToken(ev.target.value)}
            placeholder="om1_..."
            autoComplete="off"
            disabled={busy}
            className="h-8 font-mono text-xs"
          />
          <div className="flex items-center justify-between pt-0.5">
            <div className="flex items-center gap-2 text-2xs text-muted select-none">
              <Switch
                label="允许明文 HTTP"
                checked={allowInsecureHttp}
                onCheckedChange={setAllowInsecureHttp}
              />
              <span>HTTP</span>
            </div>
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
          onClick={() => setMode((m) => (m === 'pair' ? 'direct' : 'pair'))}
          className="inline-flex cursor-pointer items-center gap-1.5 text-2xs text-muted transition-colors hover:text-primary"
        >
          {mode === 'pair' ? (
            <>
              <DirectConnectIcon className="h-3 w-3" />
              <span>直连 Token</span>
            </>
          ) : (
            <>
              <PairIcon className="h-3 w-3" />
              <span>配对码</span>
            </>
          )}
        </button>
        {mode === 'pair' ? (
          <div className="flex items-center gap-1.5 text-2xs text-muted select-none">
            <Switch
              label="允许明文 HTTP"
              checked={allowInsecureHttp}
              onCheckedChange={setAllowInsecureHttp}
            />
            <span>HTTP</span>
          </div>
        ) : null}
      </div>
    </form>
  );
}
