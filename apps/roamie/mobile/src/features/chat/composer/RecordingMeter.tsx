// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useEffect, useState } from 'react';
import { View } from 'react-native';
import Svg, { Path } from 'react-native-svg';
import { useAudio } from '../../../bridge/audio';
import { native } from '../../../bridge/client';
import { activeRecordingTime } from '../../../bridge/recording';
import { Text } from '../../../design/primitives/Text';
import { useTheme } from '../../../design/Theme';
import { size, space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';

const barCount = 36;
const pitch = 5;
const center = 16;

function waveform(levels: readonly number[]) {
  return Array.from({ length: barCount }, (_, index) => {
    const amplitude = levels[index - barCount + levels.length] ?? 0;
    const half = Math.max(0.5, Math.sqrt(amplitude) * (center - 2));
    return `M${2 + index * pitch} ${center - half}v${half * 2}`;
  }).join(' ');
}

// Only this small subtree subscribes to the meter. Keep raw PCM off the JS queue.
export function RecordingMeter({
  recordingId,
  cancelling,
}: {
  recordingId: string | null;
  cancelling: boolean;
}) {
  const { t } = useLanguage();
  const { colors, reduceMotion } = useTheme();
  const audio = useAudio();
  const matched = recordingId !== null && audio.recordingId === recordingId;
  const time = activeRecordingTime(audio, recordingId);
  const [levels, setLevels] = useState<number[]>([]);
  const { elapsedMs, level } = audio;
  const countdown = !!time?.countdown;
  const finished = !!time?.finished;
  useEffect(() => {
    if (countdown || finished) native.touchFeedback('threshold');
  }, [countdown, finished]);
  useEffect(() => {
    if (matched && elapsedMs !== undefined && !finished && !reduceMotion) {
      setLevels((history) => [...history.slice(1 - barCount), level]);
    }
  }, [matched, elapsedMs, level, finished, reduceMotion]);

  const warning = countdown || cancelling;
  return (
    <View
      pointerEvents="none"
      style={{
        flex: 1,
        minHeight: size.action,
        flexDirection: 'row',
        alignItems: 'center',
        paddingHorizontal: space.small,
        gap: space.medium,
      }}
    >
      <Text
        variant="action"
        tone={warning ? 'danger' : 'ink'}
        testID={
          finished ? 'recording-finished' : countdown ? 'recording-countdown' : 'recording-time'
        }
        accessibilityLiveRegion={countdown || finished ? 'polite' : 'none'}
        numberOfLines={1}
        style={{ fontVariant: ['tabular-nums'], flexShrink: 1 }}
      >
        {!time
          ? t('preparingMic')
          : time.finished
            ? t('recordingStopped', { duration: time.duration })
            : time.countdown
              ? t('recordingRemaining', { count: time.seconds })
              : time.duration}
      </Text>
      {time && (
        <View style={{ flex: 1, overflow: 'hidden' }}>
          <Svg
            width="100%"
            height={size.buttonFace}
            viewBox={`0 0 ${barCount * pitch} ${2 * center}`}
            preserveAspectRatio="none"
          >
            <Path
              d={waveform(reduceMotion ? Array(barCount).fill(level) : levels)}
              stroke={warning ? colors.danger : colors.ink}
              strokeWidth={2.5}
              strokeLinecap="round"
            />
          </Svg>
        </View>
      )}
    </View>
  );
}
