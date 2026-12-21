// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { failureCode } from './failure';
import type { ActiveHome, Home, Machine, Pairing } from './types';

// A closed pairing remains visible for cleanup even with zero waiting messages.
export function isSelectableMachine(pairing: Pairing) {
  return pairing.blocked_outbox_count == null;
}

// Compare human names for display only. Every operation still targets the pairing instance.
export function labelMachines(pairings: readonly Pairing[]): Machine[] {
  const byName = new Map<string, Pairing[]>();
  const names = pairings.map((pairing) => {
    // A profile without a display name stores its full identifier locally.
    // Use the product name for display and disambiguate it like any other name.
    const displayName = pairing.display_name.trim();
    const name = !displayName || displayName === pairing.machine_id ? 'O-Machine' : displayName;
    const key = name.normalize('NFKC').toLowerCase();
    const matches = byName.get(key);
    if (matches) matches.push(pairing);
    else byName.set(key, [pairing]);
    return { name, key };
  });
  return pairings.map((pairing, index) => {
    const { name, key } = names[index];
    const peers = byName.get(key) ?? [];
    let label = name;
    // The status and removal prompt distinguish old connections from live ones.
    // A new pairing should not inherit a channel suffix solely because an old one remains.
    const needsChannelLabel = peers.some(
      (peer) =>
        peer !== pairing &&
        peer.machine_id === pairing.machine_id &&
        isSelectableMachine(peer) === isSelectableMachine(pairing),
    );
    if (needsChannelLabel) {
      label += ` · ${pairing.source_id}`;
    }
    const others = peers.filter((peer) => peer.machine_id !== pairing.machine_id);
    if (others.length) {
      const suffix = pairing.machine_id.slice(-6);
      const ambiguous = others.some((peer) => peer.machine_id.endsWith(suffix));
      label += ` · ${ambiguous ? pairing.machine_id : suffix}`;
    }
    return { ...pairing, label };
  });
}

export function connectedHome(home: Home): ActiveHome | null {
  const machine = home.machines.find((entry) => entry.instance_id === home.active);
  if (!machine || !isSelectableMachine(machine) || !home.active || !home.session) return null;
  return { ...home, active: home.active, session: home.session, machine };
}

// Permit only one in-flight read. Coalesced native invalidations trigger another
// complete read, so a missed event never requires replaying intermediate effects.
export class HomeReader {
  private reading = false;
  private dirty = false;
  private state: 'waiting' | 'active' | 'stopped' = 'waiting';
  private current?: Home;

  constructor(
    private readonly read: () => Promise<Home>,
    private readonly publish: (next: Home) => void,
    private readonly fail: (error: unknown) => void,
  ) {}

  // Native foreground and status callbacks can arrive before launch pairing
  // and preference restoration finish. Start with one fresh, complete read.
  start() {
    if (this.state !== 'waiting') return;
    this.state = 'active';
    return this.refresh();
  }

  private get active() {
    return this.state === 'active';
  }

  readonly refresh = async () => {
    if (!this.active) return;
    this.dirty = true;
    if (this.reading) return;
    this.reading = true;
    let retriedStaleRead = false;
    try {
      while (this.dirty && this.active) {
        this.dirty = false;
        try {
          const next = await this.read();
          if (!this.active) return;
          const previous = this.current?.session;
          if (
            previous &&
            next.session &&
            next.session.generation === previous.generation &&
            next.session.revision < previous.revision
          )
            continue;
          this.current = next;
          this.publish(next);
        } catch (error) {
          if (!retriedStaleRead && failureCode(error) === 'stale_session') {
            retriedStaleRead = true;
            this.dirty = true;
          } else if (this.active && !this.dirty) this.fail(error);
        }
      }
    } finally {
      this.reading = false;
    }
  };

  stop() {
    this.state = 'stopped';
  }
}
