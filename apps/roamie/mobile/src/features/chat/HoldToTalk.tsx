// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { Mic } from 'lucide-react-native';
import { useContext, useEffect, useRef } from 'react';
import { AppState, type GestureResponderEvent, useWindowDimensions } from 'react-native';
import { native } from '../../bridge/client';
import { ReportFailure } from '../../bridge/operations';
import type { DevicePreferences } from '../../bridge/types';
import { Action } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { size } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';

let nextHold = 0;
export type HoldState = 'idle' | 'release' | 'releaseCancel';

interface HoldProps {
  generation: string;
  input: DevicePreferences['voiceInput'];
  state: HoldState;
  feedback: (state: HoldState) => void;
  disabled: boolean;
}

export function HoldToTalk({ generation, input, state, feedback, disabled }: HoldProps) {
  const { t } = useLanguage();
  const showDialog = useDialog();
  const { height, width } = useWindowDimensions();
  const report = useContext(ReportFailure);
  const origin = useRef({ x: 0, y: 0 });
  const capture = useRef<{ started: Promise<void>; released: boolean } | null>(null);
  const label = t(input === 'dictation' ? 'dictate' : 'voiceNote');

  useEffect(() => {
    function cancel() {
      const turn = capture.current;
      if (!turn || turn.released) return;
      native.setHeld(null);
      capture.current = null;
      feedback('idle');
      void native.voice(generation, 'cancel', '').catch(() => {});
    }
    const listener = AppState.addEventListener('change', (value) => {
      if (value !== 'active') cancel();
    });
    return () => {
      listener.remove();
      cancel();
    };
  }, [feedback, generation]);

  function outside({ nativeEvent }: GestureResponderEvent) {
    return (
      Math.max(
        Math.abs(origin.current.x - nativeEvent.pageX),
        Math.abs(origin.current.y - nativeEvent.pageY),
      ) >= size.action
    );
  }

  function start() {
    if (capture.current) return;
    const token = `${generation}/${++nextHold}`;
    native.setHeld(token);
    const turn = { started: native.voice(generation, input, token), released: false };
    capture.current = turn;
    feedback('release');
    void turn.started.catch((error) => {
      if (capture.current !== turn) return;
      native.setHeld(null);
      capture.current = null;
      feedback('idle');
      report(error);
    });
  }

  function release(cancel: boolean) {
    const turn = capture.current;
    if (!turn || turn.released) return;
    turn.released = true;
    // Invalidate the native lease synchronously, even while a permission request is pending.
    native.setHeld(null);
    feedback('idle');
    void turn.started
      .then(
        () => native.voice(generation, cancel ? 'cancel' : 'finish', '').catch(report),
        () => {},
      )
      .finally(() => {
        if (capture.current === turn) capture.current = null;
      });
  }

  return (
    <Action
      label={label}
      icon={Mic}
      iconOnly
      disabled={disabled}
      tone={state === 'idle' ? 'plain' : 'surface'}
      pressRetentionOffset={{ top: height, bottom: height, left: width, right: width }}
      onPressIn={({ nativeEvent }) => {
        origin.current = { x: nativeEvent.pageX, y: nativeEvent.pageY };
      }}
      onPress={() => showDialog(label, t('release'))}
      onLongPress={start}
      delayLongPress={220}
      onTouchMove={(event) => {
        if (capture.current && !capture.current.released)
          feedback(outside(event) ? 'releaseCancel' : 'release');
      }}
      onTouchCancel={() => release(true)}
      onPressOut={(event) => release(outside(event) || AppState.currentState !== 'active')}
    />
  );
}
