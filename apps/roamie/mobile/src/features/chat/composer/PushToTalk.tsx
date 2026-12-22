// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Check from 'lucide-react-native/icons/check';
import Mic from 'lucide-react-native/icons/mic';
import X from 'lucide-react-native/icons/x';
import { useCallback, useEffect, useRef, useState } from 'react';
import { AppState, type GestureResponderEvent, Keyboard, useWindowDimensions } from 'react-native';
import { native } from '../../../bridge/client';
import { failureCode } from '../../../bridge/failure';
import { useCommand } from '../../../bridge/operations';
import type { DevicePreferences, Session } from '../../../bridge/types';
import { Action } from '../../../design/primitives/Action';
import { Sheet } from '../../../design/primitives/Sheet';
import { Text } from '../../../design/primitives/Text';
import { size } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import { RecordingMeter } from './RecordingMeter';

let nextRecording = 0;
export type RecordingState = 'idle' | 'release' | 'releaseCancel' | 'tap';
type Recording = {
  id: string;
  gesture: 'hold' | 'tap';
  started: Promise<void>;
};

export interface RecordingOptions {
  input: DevicePreferences['voiceInput'];
  capture: Session['voice']['capture'];
  microphonePermitted: boolean;
}

interface RecordingProps extends RecordingOptions {
  generation: string;
  state: RecordingState;
  feedback: (state: RecordingState) => void;
  disabled: boolean;
}

export function PushToTalk({
  generation,
  input,
  state,
  capture,
  microphonePermitted,
  feedback,
  disabled,
}: RecordingProps) {
  const { t } = useLanguage();
  const { height, width } = useWindowDimensions();
  const { busy, run, report } = useCommand();
  const origin = useRef({ x: 0, y: 0 });
  const recording = useRef<Recording | null>(null);
  const [permissionOpen, setPermissionOpen] = useState(false);
  const dictation = input === 'dictation';
  const label = t(dictation ? 'dictate' : 'voiceNote');

  const reset = useCallback(() => {
    setPermissionOpen(false);
    if (!recording.current) return;
    // Invalidate permission requests before waiting on a native command.
    native.updateRecordingIntent(recording.current.id, false);
    recording.current = null;
    feedback('idle');
  }, [feedback]);

  const cancel = useCallback(() => {
    const turn = recording.current;
    reset();
    if (turn) void native.voice(generation, 'cancel_recording', turn.id).catch(() => {});
  }, [generation, reset]);

  useEffect(() => {
    const stateChange = AppState.addEventListener('change', (value) => {
      // An OS permission dialog also hides the app. Keep the explanation
      // available on return, but never resume a recording automatically.
      if (value !== 'active' && recording.current) cancel();
    });
    const audio = native.addListener('audio', (event) => {
      // The navigation host owns the one error surface.
      const turn = recording.current;
      if (!turn) return;
      if (event.interruptedRecording ? event.interruptedRecording === turn.id : event.error)
        cancel();
    });
    return () => {
      stateChange.remove();
      audio.remove();
      cancel();
    };
  }, [cancel]);

  function explainPermission() {
    Keyboard.dismiss();
    setPermissionOpen(true);
  }

  async function requestAccess() {
    setPermissionOpen(false);
    await native.requestMicrophonePermission();
  }

  function start(gesture: Recording['gesture']) {
    if (!microphonePermitted || recording.current || disabled || AppState.currentState !== 'active')
      return;
    if (gesture === 'hold') native.touchFeedback('hold');
    const id = `${generation}/${++nextRecording}`;
    native.updateRecordingIntent(id, true);
    const turn = { id, gesture, started: native.voice(generation, input, id) };
    recording.current = turn;
    feedback(gesture === 'tap' ? 'tap' : 'release');
    void turn.started.catch((error) => {
      if (recording.current !== turn) return;
      reset();
      report(error);
    });
  }

  function send() {
    const turn = recording.current;
    if (!turn) return;
    reset();
    // A release must revoke microphone permission immediately. If setup was
    // still pending, explain why this deliberate send produced no message.
    const reportIfCurrent = (error: unknown) => {
      if (AppState.currentState === 'active' && !recording.current) report(error);
    };
    void turn.started.then(
      () => native.voice(generation, 'finish_recording', turn.id).catch(reportIfCurrent),
      (error) =>
        reportIfCurrent(
          failureCode(error) === 'operation_cancelled' ? 'recording_not_ready' : error,
        ),
    );
  }

  function outside({ nativeEvent }: GestureResponderEvent) {
    return (
      Math.max(
        Math.abs(origin.current.x - nativeEvent.pageX),
        Math.abs(origin.current.y - nativeEvent.pageY),
      ) >= size.action
    );
  }

  const tapping = state === 'tap';
  const holding = state === 'release' || state === 'releaseCancel';

  return (
    <>
      {tapping && (
        <Action
          testID="cancel-recording"
          label={t('cancelRecording')}
          icon={X}
          tone="surface"
          iconOnly
          insetIcon
          onPress={cancel}
        />
      )}
      {state !== 'idle' && <RecordingMeter cancelling={state === 'releaseCancel'} />}
      {tapping ? (
        <Action
          testID="send-recording"
          label={t(dictation ? 'sendDictation' : 'sendRecording')}
          icon={Check}
          tone="primary"
          iconOnly
          insetIcon
          disabled={capture.state !== 'listening' || !capture.speech_detected}
          onPress={send}
        />
      ) : (
        <Action
          testID="recording-control"
          label={label}
          accessibilityHint={t('recordingHint')}
          icon={Mic}
          iconOnly
          disabled={disabled && !holding}
          insetIcon
          tone={holding ? 'primary' : 'surface'}
          pressRetentionOffset={{ top: height, bottom: height, left: width, right: width }}
          onPressIn={({ nativeEvent }) => {
            origin.current = { x: nativeEvent.pageX, y: nativeEvent.pageY };
          }}
          onPress={(event) => {
            if (outside(event)) return;
            if (microphonePermitted) start('tap');
            else explainPermission();
          }}
          onLongPress={microphonePermitted ? () => start('hold') : explainPermission}
          delayLongPress={220}
          onTouchMove={(event) => {
            if (recording.current?.gesture !== 'hold') return;
            const next = outside(event) ? 'releaseCancel' : 'release';
            if (next !== state) {
              native.touchFeedback('threshold');
              feedback(next);
            }
          }}
          onTouchCancel={cancel}
          onTouchEnd={(event) => {
            if (recording.current?.gesture !== 'hold') return;
            if (outside(event) || AppState.currentState !== 'active') cancel();
            else send();
          }}
        />
      )}
      {permissionOpen && (
        <Sheet title={label} dismiss={cancel}>
          <Text>{t(dictation ? 'recordingTextNotice' : 'recordingAudioNotice')}</Text>
          <Action
            icon={Mic}
            testID="allow-microphone"
            label={t('enableMicrophone')}
            tone="primary"
            busy={busy}
            disabled={disabled || busy}
            onPress={() => run(requestAccess)}
          />
        </Sheet>
      )}
    </>
  );
}
