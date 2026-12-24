// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Reply from 'lucide-react-native/icons/reply';
import { type ReactNode, useRef, useState } from 'react';
import { View } from 'react-native';
import { Gesture, GestureDetector } from 'react-native-gesture-handler';
import Animated, {
  Easing,
  type SharedValue,
  useAnimatedStyle,
  useSharedValue,
  withTiming,
} from 'react-native-reanimated';
import { scheduleOnRN } from 'react-native-worklets';
import { native } from '../../../bridge/client';
import type { Message, Part } from '../../../bridge/types';
import type { ActionAlternatives } from '../../../design/primitives/Action';
import { useTheme } from '../../../design/Theme';
import { motion, radius, size, space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import type { SelectedPhoto } from '../../../media/PhotoViewer';
import { MessageTime } from './MessageTime';
import {
  directionSlop,
  replyArmed,
  replyDisplacement,
  shouldCommitReply,
  timeRevealDistance,
} from './replyGesture';

export type MessageSelection = {
  message: Message;
  part: Exclude<Part, { kind: 'presentation' }>;
  top: number;
};

export type SelectedMessagePhoto = SelectedPhoto & { eventId: string };
export type MessageInteraction = {
  openPhoto: (selection: SelectedMessagePhoto) => void;
  liftedPhoto?: number;
  message: Message;
  highlighted: boolean;
  time: string;
  timeOffset: SharedValue<number>;
  reply?: (eventId: string) => void;
  select: (selection: MessageSelection) => void;
};

function thresholdFeedback() {
  native.touchFeedback('threshold');
}

// The left gesture belongs to the list. The right gesture belongs only to
// the touched part. Never change a draft on threshold crossing or cancellation.
export function MessageGesture({
  interaction,
  part,
  wide,
  scrollable,
  children,
}: {
  interaction: MessageInteraction;
  part: Exclude<Part, { kind: 'presentation' }>;
  wide: boolean;
  scrollable: boolean;
  children: (alternatives?: ActionAlternatives, focused?: boolean) => ReactNode;
}) {
  const { message, timeOffset, reply, select } = interaction;
  const { colors, reduceMotion } = useTheme();
  const { t } = useLanguage();
  const frame = useRef<View>(null);
  const [focused, setFocused] = useState(false);
  const downX = useSharedValue(0);
  const direction = useSharedValue(0);
  const armed = useSharedValue(false);
  const displacement = useSharedValue(0);
  const canReply = !!reply;

  function showMenu(touchTop?: number) {
    const node = frame.current;
    if (!node?.isConnected) return;
    const top = touchTop ?? node.getBoundingClientRect().top;
    if (touchTop !== undefined) native.touchFeedback('hold');
    select({ message, part, top });
  }
  function commitReply() {
    if (frame.current?.isConnected) reply?.(message.event_id);
  }

  const hold = Gesture.LongPress()
    .minDuration(motion.hold)
    .maxDistance(directionSlop)
    .onStart(({ absoluteY, y }) => {
      scheduleOnRN(showMenu, absoluteY - y);
    });
  // A table or code block owns horizontal scrolling. Holding the message
  // still offers Reply, in addition to the screen-reader actions.
  const drag = Gesture.Pan()
    .enabled(!scrollable)
    .maxPointers(1)
    .activeOffsetX([-directionSlop, directionSlop])
    .failOffsetY([-directionSlop, directionSlop])
    .onBegin(({ absoluteX }) => {
      downX.value = absoluteX;
    })
    .onUpdate(({ absoluteX }) => {
      // Android can report translationX=0 when a pan becomes active.
      const translationX = absoluteX - downX.value;
      if (!direction.value) direction.value = Math.sign(translationX);
      if (direction.value < 0) {
        timeOffset.value = Math.min(timeRevealDistance, Math.max(0, -translationX));
      } else if (canReply) {
        displacement.value = replyDisplacement(translationX);
        const ready = replyArmed(translationX, armed.value);
        if (ready && !armed.value) scheduleOnRN(thresholdFeedback);
        armed.value = ready;
      }
    })
    .onFinalize(({ absoluteX }, completed) => {
      const translationX = absoluteX - downX.value;
      const settle = {
        duration: reduceMotion ? 0 : motion.reveal,
        easing: Easing.out(Easing.cubic),
      };
      if (direction.value < 0) timeOffset.value = withTiming(0, settle);
      if (direction.value > 0) {
        if (
          shouldCommitReply({
            distance: translationX,
            armed: armed.value,
            completed,
            enabled: canReply,
          })
        ) {
          if (!armed.value) scheduleOnRN(thresholdFeedback);
          scheduleOnRN(commitReply);
        }
        displacement.value = withTiming(0, settle);
      }
      direction.value = 0;
      armed.value = false;
    });
  const shift = useAnimatedStyle(() => ({ transform: [{ translateX: displacement.value }] }));
  const indicator = useAnimatedStyle(() => ({
    opacity: Math.min(displacement.value / size.buttonFace, 1),
    transform: [
      { translateX: Math.min(space.small, displacement.value - size.buttonFace - space.tiny) },
      { scale: 0.7 + 0.3 * Math.min(1, displacement.value / size.buttonFace) },
    ],
    backgroundColor: armed.value ? colors.primary : colors.raised,
  }));
  const readyIcon = useAnimatedStyle(() => ({ opacity: armed.value ? 1 : 0 }));
  // The element with the primary action also owns the alternatives. A
  // screen reader can open an image and reply to it without two focus stops.
  const label =
    part.kind === 'text' ? part.text : part.kind === 'unsupported' ? t('unsupported') : undefined;
  const alternatives: ActionAlternatives = {
    accessibilityActions: [
      { name: 'longpress', label: t('messageOptions') },
      ...(reply ? [{ name: 'reply', label: t('reply') }] : []),
    ],
    onAccessibilityAction: ({ nativeEvent }) => {
      if (nativeEvent.actionName === 'reply') commitReply();
      if (nativeEvent.actionName === 'longpress') showMenu();
    },
  };
  return (
    <View
      style={{
        alignSelf: 'stretch',
        justifyContent: 'center',
        alignItems: message.role === 'user' ? 'flex-end' : 'flex-start',
      }}
    >
      <MessageTime offset={timeOffset} time={interaction.time} />
      {canReply && (
        <Animated.View
          pointerEvents="none"
          style={[
            {
              position: 'absolute',
              left: 0,
              width: size.buttonFace,
              height: size.buttonFace,
              borderRadius: radius.round,
              alignItems: 'center',
              justifyContent: 'center',
            },
            indicator,
          ]}
        >
          <Reply size={size.smallIcon} color={colors.secondary} />
          <Animated.View style={[{ position: 'absolute' }, readyIcon]}>
            <Reply size={size.smallIcon} color={colors.onPrimary} />
          </Animated.View>
        </Animated.View>
      )}
      <GestureDetector gesture={Gesture.Race(hold, drag)}>
        <Animated.View
          ref={frame}
          collapsable={false}
          accessible={!!label}
          onFocus={() => setFocused(true)}
          onBlur={() => setFocused(false)}
          accessibilityLabel={label}
          {...(part.kind === 'blob' ? undefined : alternatives)}
          style={[
            {
              minHeight: size.action,
              minWidth: size.action,
              maxWidth: '88%',
              width: wide ? '88%' : undefined,
              justifyContent: 'center',
              alignItems: message.role === 'user' ? 'flex-end' : 'flex-start',
            },
            shift,
          ]}
        >
          {children(part.kind === 'blob' ? alternatives : undefined, focused)}
        </Animated.View>
      </GestureDetector>
    </View>
  );
}
