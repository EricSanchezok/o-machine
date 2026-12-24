// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Menu from 'lucide-react-native/icons/menu';
import Mic from 'lucide-react-native/icons/mic';
import MicOff from 'lucide-react-native/icons/mic-off';
import Phone from 'lucide-react-native/icons/phone';
import PhoneOff from 'lucide-react-native/icons/phone-off';
import type { ReactNode } from 'react';
import { useWindowDimensions, View } from 'react-native';
import { RoamieAvatar } from '../../avatar/RoamieAvatar';
import { useCallCountdown, usePlaying } from '../../bridge/audio';
import { native } from '../../bridge/client';
import { useCommand } from '../../bridge/operations';
import type { ActiveHome, Session } from '../../bridge/types';
import type { CallStatus } from '../../bridge/voiceCall';
import { Action } from '../../design/primitives/Action';
import { Text } from '../../design/primitives/Text';
import { isNarrowColumn, size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';

export function conversationStatus({ environment, history }: Session) {
  if (environment.network === 'offline') return 'offline';
  if (environment.data === 'disconnected') return 'reconnecting';
  if (environment.data === 'connected' && history.synchronization !== 'current')
    return 'awaitingSync';
  return environment.data;
}

export function ConversationHeader({
  home,
  visible,
  menu,
  details,
  voice,
  measured,
  navigation,
}: {
  navigation?: ReactNode;
  home: ActiveHome;
  visible: boolean;
  menu: () => void;
  details: () => void;
  voice: () => void;
  measured: (height: number) => void;
}) {
  const { t } = useLanguage();
  const { machine, session } = home;
  const status = conversationStatus(session);
  const label = machine.label;
  const { width, fontScale } = useWindowDimensions();
  const playing = usePlaying();
  const compact = isNarrowColumn(width, fontScale);
  return (
    <View
      pointerEvents="box-none"
      style={{
        position: 'absolute',
        top: 0,
        left: 0,
        right: 0,
        paddingHorizontal: compact ? space.small : space.regular,
        paddingVertical: space.small,
        flexDirection: 'row',
        alignItems: 'center',
        gap: compact ? space.tiny : space.small,
      }}
      onLayout={(event) => measured(event.nativeEvent.layout.height)}
    >
      <Action label={t('menu')} iconOnly icon={Menu} tone="floating" onPress={menu} testID="menu" />
      <Action
        tone="floating"
        label={status === 'connected' ? label : [label, t(status)].join(', ')}
        accessibilityHint={t('conversationDetails')}
        testID="conversation-details"
        onPress={details}
        style={{
          flexShrink: 1,
          gap: space.snug,
          paddingLeft: space.small,
          paddingRight: space.inset,
          paddingVertical: space.tiny,
        }}
      >
        <RoamieAvatar
          state={session.avatar === 'speaking' && !playing ? 'waiting' : session.avatar}
          size={size.buttonFace}
          visible={visible}
        />
        <View style={{ flexShrink: 1 }}>
          <Text variant="action" numberOfLines={1} ellipsizeMode="middle">
            {label}
          </Text>
          {status !== 'connected' && (
            <Text
              tone="secondary"
              variant="caption"
              numberOfLines={1}
              accessibilityLiveRegion="polite"
            >
              {t(status)}
            </Text>
          )}
        </View>
      </Action>
      <View pointerEvents="none" style={{ flex: 1 }} />
      {navigation}
      {machine.control && (
        <Action
          icon={Phone}
          iconOnly
          tone="floating"
          label={t('voiceChat')}
          disabled={session.voice.mode === 'push_to_talk'}
          onPress={voice}
          testID="voice-chat"
        />
      )}
    </View>
  );
}

export function CallStrip({
  generation,
  status,
  voice,
}: {
  generation: string;
  status: CallStatus;
  voice: () => void;
}) {
  const { t } = useLanguage();
  const { busy, run } = useCommand();
  const { run: hangUp } = useCommand();
  const muted = status === 'muted';
  const seconds = useCallCountdown(status === 'listening');
  const label = seconds ? t('utteranceRemaining', { count: seconds }) : t(status);
  return (
    <View
      style={{
        flexDirection: 'row',
        alignItems: 'center',
        gap: space.small,
        paddingHorizontal: space.medium,
      }}
    >
      <Action
        label={t(muted ? 'unmute' : 'mute')}
        icon={muted ? MicOff : Mic}
        iconOnly
        disabled={busy || status === 'preparingMic'}
        onPress={() => run(() => native.voice(generation, muted ? 'unmute' : 'mute', ''))}
      />
      <Action tone="surface" style={{ flex: 1 }} label={label} onPress={voice} />
      <Action
        label={t('endCall')}
        iconOnly
        icon={PhoneOff}
        tone="danger"
        onPress={() => hangUp(() => native.voice(generation, 'stop', ''))}
      />
    </View>
  );
}
