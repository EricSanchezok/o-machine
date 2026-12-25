// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Check from 'lucide-react-native/icons/check';
import Mic from 'lucide-react-native/icons/mic';
import X from 'lucide-react-native/icons/x';
import { useCallback, useEffect, useRef, useState } from 'react';
import { AppState, Keyboard, useWindowDimensions } from 'react-native';
import { useRecordingReady } from '../../../bridge/audio';
import { native } from '../../../bridge/client';
import { failureCode } from '../../../bridge/failure';
import { useCommand } from '../../../bridge/operations';
import { shouldCancelRecording } from '../../../bridge/recording';
import type { DevicePreferences, Session } from '../../../bridge/types';
import { Action } from '../../../design/primitives/Action';
import { Sheet } from '../../../design/primitives/Sheet';
import { Text } from '../../../design/primitives/Text';
import { size } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import { RecordingMeter } from './RecordingMeter';
import { HoldGesture } from './recordingGesture';

let nextRecording = 0;
export type RecordingState = 'idle' | 'hold' | 'holdCancel' | 'tap';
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

interface VoiceRecorderProps extends RecordingOptions {
  generation: string;
  state: RecordingState;
  onStateChange: (state: RecordingState) => void;
  disabled: boolean;
}

export function VoiceRecorder({
  generation,
  input,
  state,
  capture,
  microphonePermitted,
  onStateChange,
  disabled,
}: VoiceRecorderProps) {
  const { t } = useLanguage();
  const { height, width } = useWindowDimensions();
  const { busy, run, report } = useCommand();
  const gesture = useRef(new HoldGesture(size.action));
  const recording = useRef<Recording | null>(null);
  const [recordingId, setRecordingId] = useState<string | null>(null);
  const [permissionOpen, setPermissionOpen] = useState(false);
  const recordingReady = useRecordingReady(recordingId);
  const dictation = input === 'dictation';
  const label = t(dictation ? 'dictate' : 'voiceNote');

  const dismissPermission = useCallback(() => setPermissionOpen(false), []);

  const reset = useCallback(() => {
    gesture.current.reset();
    setRecordingId(null);
    if (!recording.current) return;
    // Invalidate permission requests before waiting on a native command.
    native.updateRecordingIntent(recording.current.id, false);
    recording.current = null;
    onStateChange('idle');
  }, [onStateChange]);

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
      if (shouldCancelRecording(event, turn.id)) cancel();
    });
    return () => {
      stateChange.remove();
      audio.remove();
      setPermissionOpen(false);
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

  function start(kind: Recording['gesture']) {
    if (!microphonePermitted || recording.current || disabled || AppState.currentState !== 'active')
      return;
    if (kind === 'hold') {
      native.touchFeedback('hold');
      gesture.current.beginHold();
    }
    const id = `${generation}/${++nextRecording}`;
    native.updateRecordingIntent(id, true);
    const turn = { id, gesture: kind, started: native.voice(generation, input, id) };
    recording.current = turn;
    setRecordingId(id);
    onStateChange(kind === 'tap' ? 'tap' : 'hold');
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

  const tapping = state === 'tap';
  const holding = state === 'hold' || state === 'holdCancel';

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
      {state !== 'idle' && (
        <RecordingMeter
          key={recordingId ?? 'pending'}
          recordingId={recordingId}
          cancelling={state === 'holdCancel'}
        />
      )}
      {tapping ? (
        <Action
          testID="send-recording"
          label={t(dictation ? 'sendDictation' : 'sendRecording')}
          icon={Check}
          tone="primary"
          iconOnly
          insetIcon
          disabled={!recordingReady || capture.state !== 'listening' || !capture.speech_detected}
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
            gesture.current.pressIn(nativeEvent);
          }}
          onPress={({ nativeEvent }) => {
            const cancelled = gesture.current.isOutside(nativeEvent);
            gesture.current.reset();
            if (cancelled) return;
            if (microphonePermitted) start('tap');
            else explainPermission();
          }}
          onLongPress={microphonePermitted ? () => start('hold') : explainPermission}
          delayLongPress={220}
          onTouchMove={({ nativeEvent }) => {
            if (recording.current?.gesture !== 'hold') return;
            const next = gesture.current.move(nativeEvent);
            if (next) {
              native.touchFeedback('threshold');
              onStateChange(next);
            }
          }}
          onTouchCancel={({ nativeEvent }) => {
            if (recording.current?.gesture !== 'hold') {
              gesture.current.reset();
              return;
            }
            if (!gesture.current.matchesTouch(nativeEvent)) return;
            cancel();
          }}
          onTouchEnd={({ nativeEvent }) => {
            if (recording.current?.gesture !== 'hold') return;
            if (!gesture.current.matchesTouch(nativeEvent)) return;
            const outside = gesture.current.isOutside(nativeEvent);
            if (outside || AppState.currentState !== 'active') cancel();
            else send();
          }}
          onPressOut={() => {
            // If another responder terminates the press without onTouchCancel,
            // cancel an active hold after this dispatch turn finishes.
            const press = gesture.current.pressId;
            queueMicrotask(() => {
              if (gesture.current.pressId !== press) return;
              if (recording.current?.gesture === 'hold') cancel();
              else gesture.current.reset();
            });
          }}
        />
      )}
      {permissionOpen && (
        <Sheet title={label} dismiss={dismissPermission}>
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
