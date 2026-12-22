// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useCallback, useEffect, useRef, useState } from 'react';
import { native } from '../bridge/client';
import { failureTitle } from '../bridge/failure';
import type { ExternalEntry, VerifiedDestination } from '../bridge/types';

export type NavigationEntry =
  | ExternalEntry
  | { kind: 'checking' }
  | { kind: 'verified'; destination: VerifiedDestination }
  | {
      kind: 'failed';
      message: 'destinationCheck' | 'destinationUnavailable' | 'shareNeedsPairing';
    };

// Resolution can switch machines and remount the conversation. Keep its owner
// above the keyed dialog scope so no second consumer can redeem the same entry.
export function useExternalEntry(ready: boolean) {
  const [entry, setEntry] = useState<NavigationEntry | null>(null);
  const checking = useRef<string | null>(null);
  const consumeEntry = useCallback(
    () => setEntry((current) => (current === entry ? null : current)),
    [entry],
  );
  const resolveDestination = useCallback(async (id: string, open: boolean, stopVoice?: string) => {
    if (checking.current !== null) return;
    checking.current = id;
    setEntry({ kind: 'checking' });
    try {
      if (stopVoice) {
        try {
          await native.voice(stopVoice, 'stop', '');
        } catch (error) {
          await native.resolveDestination(id, false);
          throw error;
        }
      }
      const result = await native.resolveDestination(id, open);
      setEntry(result ? { kind: 'verified', destination: JSON.parse(result) } : null);
    } catch (error) {
      setEntry({
        kind: 'failed',
        message:
          failureTitle(error) === 'networkRequired' ? 'destinationCheck' : 'destinationUnavailable',
      });
    } finally {
      checking.current = null;
    }
  }, []);
  const discardShare = useCallback(async (id: string, needsPairing: boolean) => {
    if (checking.current !== null) return;
    checking.current = id;
    setEntry({ kind: 'checking' });
    try {
      await native.resolveShare(id, null, null, false);
      setEntry(needsPairing ? { kind: 'failed', message: 'shareNeedsPairing' } : null);
    } catch {
      setEntry({ kind: 'unavailable' });
    } finally {
      checking.current = null;
    }
  }, []);
  // External entries are consumed serially. Never replace an open confirmation.
  const canReceive = ready && !entry;
  useEffect(() => {
    if (!canReceive) return;
    let live = true;
    let reading = false;
    let dirty = false;
    async function nextEntry() {
      dirty = true;
      if (reading) return;
      reading = true;
      try {
        while (dirty && live) {
          dirty = false;
          const next = await native.nextEntry();
          if (live && next) {
            live = false;
            setEntry(next);
          }
        }
      } catch {
        if (live) setEntry({ kind: 'unavailable' });
      } finally {
        reading = false;
      }
    }
    const opened = native.addListener('entry', nextEntry);
    void nextEntry();
    return () => {
      live = false;
      opened.remove();
    };
  }, [canReceive]);

  return { entry, consumeEntry, resolveDestination, discardShare };
}
