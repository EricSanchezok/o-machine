// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Mic from 'lucide-react-native/icons/mic';
import Square from 'lucide-react-native/icons/square';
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
  const [review, setReview] = useState(false);
  const dictation = input === 'dictation';
  const label = t(dictation ? 'dictate' : 'voiceNote');

  const reset = useCallback(() => {
    setReview(false);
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
      // The navigation host displays the failure after the recording sheet closes.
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

  function showControls() {
    Keyboard.dismiss();
    setReview(true);
  }

  async function requestAccess() {
    try {
      await native.requestMicrophonePermission();
    } catch (error) {
      setReview(false);
      throw error;
    }
  }

  function start(gesture: Recording['gesture']) {
    if (!microphonePermitted || recording.current || disabled || AppState.currentState !== 'active')
      return;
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

  return (
    <>
      <Action
        testID="recording-control"
        label={label}
        accessibilityHint={t('recordingHint')}
        icon={Mic}
        iconOnly
        disabled={disabled}
        insetIcon
        tone={state === 'idle' ? 'surface' : 'primary'}
        pressRetentionOffset={{ top: height, bottom: height, left: width, right: width }}
        onPressIn={({ nativeEvent }) => {
          origin.current = { x: nativeEvent.pageX, y: nativeEvent.pageY };
        }}
        onPress={(event) => {
          // Moving before the long-press threshold can still produce a press.
          if (!outside(event)) showControls();
        }}
        onLongPress={microphonePermitted ? () => start('hold') : showControls}
        delayLongPress={220}
        onTouchMove={(event) => {
          if (recording.current?.gesture === 'hold')
            feedback(outside(event) ? 'releaseCancel' : 'release');
        }}
        onTouchCancel={cancel}
        onTouchEnd={(event) => {
          if (recording.current?.gesture !== 'hold') return;
          if (outside(event) || AppState.currentState !== 'active') cancel();
          else send();
        }}
      />
      {review && (
        <Sheet title={t(dictation ? 'useDictation' : 'recordOnly')} dismiss={cancel}>
          {state === 'tap' ? (
            <>
              <Text accessibilityLiveRegion="polite" tone="live">
                {t(
                  capture.state !== 'listening'
                    ? 'loading'
                    : capture.speech_detected
                      ? 'voiceDetected'
                      : 'listening',
                )}
              </Text>
              <Action
                testID="cancel-recording"
                label={t('cancelRecording')}
                tone="surface"
                onPress={cancel}
              />
              <Action
                testID="send-recording"
                label={t(dictation ? 'sendDictation' : 'sendRecording')}
                icon={Square}
                tone="primary"
                disabled={capture.state !== 'listening' || !capture.speech_detected}
                onPress={send}
              />
            </>
          ) : (
            <>
              <Text>{t(dictation ? 'recordingTextNotice' : 'recordingAudioNotice')}</Text>
              <Text tone="secondary" variant="detail">
                {t('recordingShortcut')}
              </Text>
              <Action
                icon={Mic}
                testID={microphonePermitted ? 'start-recording' : 'allow-microphone'}
                label={t(microphonePermitted ? 'record' : 'enableMicrophone')}
                tone="primary"
                busy={busy}
                disabled={disabled || busy}
                onPress={microphonePermitted ? () => start('tap') : () => run(requestAccess)}
              />
            </>
          )}
        </Sheet>
      )}
    </>
  );
}
