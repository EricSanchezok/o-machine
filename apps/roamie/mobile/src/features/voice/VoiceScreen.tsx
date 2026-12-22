// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ChevronDown from 'lucide-react-native/icons/chevron-down';
import Headphones from 'lucide-react-native/icons/headphones';
import Mic from 'lucide-react-native/icons/mic';
import MicOff from 'lucide-react-native/icons/mic-off';
import Phone from 'lucide-react-native/icons/phone';
import PhoneOff from 'lucide-react-native/icons/phone-off';
import Shield from 'lucide-react-native/icons/shield';
import { useState } from 'react';
import { ScrollView, useWindowDimensions, View } from 'react-native';
import { RoamieAvatar } from '../../avatar/RoamieAvatar';
import { useAudio } from '../../bridge/audio';
import { native } from '../../bridge/client';
import { useCommand } from '../../bridge/operations';
import { recordingTime } from '../../bridge/recording';
import type { ActiveHome, VoiceCommand } from '../../bridge/types';
import { recentCallCaptions, voiceCallStatus } from '../../bridge/voiceCall';
import { Action, Row } from '../../design/primitives/Action';
import { Page } from '../../design/primitives/Page';
import { Sheet } from '../../design/primitives/Sheet';
import { Text } from '../../design/primitives/Text';
import { size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';

export function VoiceScreen({
  home,
  visible,
  minimize,
  end,
}: {
  home: ActiveHome;
  visible: boolean;
  minimize: () => void;
  end: () => void;
}) {
  const { t } = useLanguage();
  const { width, height } = useWindowDimensions();
  const { session } = home;
  const { run, busy } = useCommand();
  const audio = useAudio();
  const [openPanel, setOpenPanel] = useState<'privacy' | 'route'>();
  const [beforeCall, setBeforeCall] = useState(() => session.messages.at(-1)?.event_id);
  const status = voiceCallStatus(session, audio) ?? (busy ? 'preparingMic' : null);
  const starting = status === 'preparingMic';
  const time = status === 'listening' ? recordingTime(audio) : null;
  const stage = starting || status === 'preparingVoice' ? 'waiting' : session.avatar;
  const active = status !== null && !audio.muted;
  const captions = status ? recentCallCaptions(session.messages, beforeCall) : [];

  function command(action: VoiceCommand, argument = '') {
    void run(() => native.voice(session.generation, action, argument));
  }

  function startCall() {
    setBeforeCall(session.messages.at(-1)?.event_id);
    command('hands_free');
  }

  const routeName = (name: string) =>
    t(
      name === 'speaker' || name === 'earpiece' || name === 'bluetooth' || name === 'wired'
        ? name
        : 'systemRoute',
    );
  const route = audio.routes.find((item) => item.id === audio.route);

  // Keep the primary control mounted when start becomes hangup. A second tap
  // may already be in progress as the first device and session updates arrive.
  const controls = (
    <View
      style={{
        flexDirection: 'row',
        alignItems: 'center',
        justifyContent: 'space-evenly',
        gap: space.small,
      }}
    >
      {status && (
        <Action
          tone="surface"
          label={t(audio.muted ? 'unmute' : 'mute')}
          iconOnly
          icon={audio.muted ? MicOff : Mic}
          disabled={busy || starting}
          onPress={() => command(audio.muted ? 'unmute' : 'mute')}
        />
      )}
      <Action
        testID={status ? 'end-call' : 'start-call'}
        label={t(status ? 'endCall' : 'startCall')}
        tone="primary"
        icon={status ? PhoneOff : Phone}
        onPress={status ? end : startCall}
        style={{
          minHeight: size.bar,
          flexShrink: 1,
          paddingHorizontal: status ? space.regular : space.section,
        }}
      />
      {status && (
        <Action
          label={route ? routeName(route.name) : t('route')}
          iconOnly
          icon={Headphones}
          tone="surface"
          onPress={() => setOpenPanel('route')}
          disabled={busy || starting || !audio.routes.length}
        />
      )}
    </View>
  );

  return (
    <Page
      title={home.machine.label}
      scroll={false}
      footer={controls}
      leading={
        !status ? (
          <Action
            iconOnly
            tone="floating"
            icon={Shield}
            label={t('voicePrivacy')}
            onPress={() => setOpenPanel('privacy')}
          />
        ) : undefined
      }
      action={
        <Action
          iconOnly
          tone="floating"
          icon={ChevronDown}
          label={t('collapse')}
          onPress={minimize}
        />
      }
    >
      <ScrollView
        contentContainerStyle={{
          flexGrow: 1,
          alignItems: 'center',
          justifyContent: 'center',
          padding: space.wide,
          gap: space.large,
        }}
      >
        <RoamieAvatar
          state={active ? stage : 'idle'}
          level={active ? audio.level : 0}
          visible={visible && !openPanel}
          size={Math.min(width * 0.42, height * 0.3, size.thumbnail * 2)}
        />
        {status && (
          <Text
            variant="body"
            tone={time?.countdown ? 'danger' : 'secondary'}
            accessibilityLiveRegion="polite"
            style={{ textAlign: 'center' }}
          >
            {time?.countdown
              ? t('utteranceRemaining', { count: time.seconds })
              : t(status === 'speaking' ? 'interruptHint' : status)}
          </Text>
        )}
        {captions.map((caption) => (
          <Text
            key={caption.id}
            variant="body"
            numberOfLines={5}
            tone={caption.role === 'user' ? 'secondary' : 'ink'}
            style={{ textAlign: 'center' }}
          >
            {caption.text}
          </Text>
        ))}
      </ScrollView>
      {openPanel === 'privacy' && (
        <Sheet title={t('voicePrivacy')} dismiss={() => setOpenPanel(undefined)}>
          <Text style={{ paddingHorizontal: space.small, paddingBottom: space.medium }}>
            {t('voicePrivacyDetails', { name: home.machine.label })}
          </Text>
        </Sheet>
      )}
      {openPanel === 'route' && (
        <Sheet title={t('route')} dismiss={() => setOpenPanel(undefined)}>
          {audio.routes.map((item) => (
            <Row
              key={item.id}
              title={routeName(item.name)}
              detail={item.id === audio.route ? t('selected') : undefined}
              onPress={() => {
                setOpenPanel(undefined);
                command('route', item.id);
              }}
            />
          ))}
        </Sheet>
      )}
    </Page>
  );
}
