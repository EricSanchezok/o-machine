import { Link2 } from 'lucide-react';
import { type FormEvent, useState } from 'react';
import { toast } from 'sonner';
import { homieBridge } from '@/bridge/client';
import { Button, Card, Input, ScrollArea, Section } from '@/design/primitives';

export function PairingView() {
  const [pairingUri, setPairingUri] = useState('');
  const [deviceLabel, setDeviceLabel] = useState('Homie Desktop');

  async function handlePair(ev: FormEvent) {
    ev.preventDefault();
    if (!pairingUri.trim()) {
      toast.warning('Enter a pairing URI from oms or om pair create');
      return;
    }
    try {
      await homieBridge.pairMachine({
        pairingUri: pairingUri.trim(),
        machineName: null,
        deviceLabel: deviceLabel.trim() || null,
        allowInsecureHttp: false,
      });
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Phase 1 scaffold placeholder.';
      toast.info('Pairing flow lands in Phase 1', { description: message });
    }
  }

  return (
    <ScrollArea className="h-full" viewportClassName="space-y-4 pr-1">
      <Section
        title="Pair with O-Machine"
        description="Homie connects natively via crates/sdk with its own independent channel timeline."
      >
        <Card>
          <form onSubmit={handlePair} className="space-y-3">
            <div className="space-y-1">
              <label htmlFor="pairing-uri" className="text-xs font-medium text-secondary">
                Pairing URI
              </label>
              <Input
                id="pairing-uri"
                value={pairingUri}
                onChange={(ev) => setPairingUri(ev.target.value)}
                placeholder="om://p/..."
                autoComplete="off"
              />
            </div>
            <div className="space-y-1">
              <label htmlFor="device-label" className="text-xs font-medium text-secondary">
                Device Label
              </label>
              <Input
                id="device-label"
                value={deviceLabel}
                onChange={(ev) => setDeviceLabel(ev.target.value)}
                placeholder="Homie Desktop"
              />
            </div>
            <Button variant="primary" size="md" type="submit" className="w-full">
              <Link2 className="h-3.5 w-3.5" />
              <span>Pair Server</span>
            </Button>
          </form>
        </Card>
      </Section>
    </ScrollArea>
  );
}
