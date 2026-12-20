// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { failureCode } from './failure';
import type { ActiveHome, Home } from './types';

export function connectedHome(home: Home): ActiveHome | null {
  const machine = home.machines.find((entry) => entry.instance_id === home.active);
  if (!machine || !home.active || !home.session) return null;
  return { ...home, active: home.active, session: home.session, machine };
}

// Permit only one in-flight read. Coalesced native invalidations trigger another
// complete read, so a missed event never requires replaying intermediate effects.
export class HomeReader {
  private reading = false;
  private dirty = false;
  private stopped = false;
  private current?: Home;

  constructor(
    private readonly read: () => Promise<Home>,
    private readonly publish: (next: Home) => void,
    private readonly fail: (error: unknown) => void,
  ) {}

  readonly refresh = async () => {
    this.dirty = true;
    if (this.reading || this.stopped) return;
    this.reading = true;
    let retriedStaleRead = false;
    try {
      while (this.dirty && !this.stopped) {
        this.dirty = false;
        try {
          const next = await this.read();
          if (this.stopped) return;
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
          } else if (!this.stopped && !this.dirty) this.fail(error);
        }
      }
    } finally {
      this.reading = false;
    }
  };

  stop() {
    this.stopped = true;
  }
}
