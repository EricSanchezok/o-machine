// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useCallback, useId, useLayoutEffect, useRef, useState } from 'react';
import { usePreviewOwner } from '../../bridge/audio';
import { native } from '../../bridge/client';
import type { SpeechProfile } from '../../bridge/types';
import { useLanguage } from '../../i18n/Language';

// A delayed stop from an old sample must not stop the next sample or a conversation.
export function useVoicePreview(generation: string, visible: boolean) {
  const { language } = useLanguage();
  const screen = useId();
  const sequence = useRef(0);
  const current = useRef<string | undefined>(undefined);
  const [sample, setSample] = useState<{ owner: string; voice: string }>();
  const playing = usePreviewOwner() === sample?.owner ? sample?.voice : undefined;

  const stop = useCallback(async () => {
    const owner = current.current;
    current.current = undefined;
    if (owner) await native.voice(generation, 'stop_preview', owner);
  }, [generation]);

  useLayoutEffect(() => {
    if (!visible) return;
    return () => {
      void stop().catch(() => {});
    };
  }, [visible, stop]);

  async function preview(service: SpeechProfile, voice: string, speed: number | null) {
    if (!visible) return;
    if (playing === voice) return stop();
    const owner = `${screen}-${++sequence.current}`;
    current.current = owner;
    setSample({ owner, voice });
    try {
      await native.previewVoice(
        generation,
        owner,
        service.namespace,
        voice,
        language === 'zh-Hans',
        service.revision,
        speed,
      );
      // Navigation or sheet dismissal can overtake the asynchronous native start.
      if (current.current !== owner) await native.voice(generation, 'stop_preview', owner);
    } catch (error) {
      if (current.current === owner) {
        current.current = undefined;
        throw error;
      }
    }
  }

  return { playing, preview, stop };
}
