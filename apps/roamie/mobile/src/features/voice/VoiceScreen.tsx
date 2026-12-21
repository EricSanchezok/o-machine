// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ChevronDown from 'lucide-react-native/icons/chevron-down';
import Headphones from 'lucide-react-native/icons/headphones';
import Mic from 'lucide-react-native/icons/mic';
import MicOff from 'lucide-react-native/icons/mic-off';
import Phone from 'lucide-react-native/icons/phone';
import PhoneOff from 'lucide-react-native/icons/phone-off';
import { useState } from 'react';
import { ScrollView, useWindowDimensions, View } from 'react-native';
import { RoamieAvatar } from '../../avatar/RoamieAvatar';
import { useAudio } from '../../bridge/audio';
import { native } from '../../bridge/client';
import { useCommand } from '../../bridge/operations';
import type { ActiveHome, VoiceCommand } from '../../bridge/types';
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
  const [routesOpen, setRoutesOpen] = useState(false);
  const [firstEvent] = useState(() => session.messages.at(-1)?.event_id);
  const active = session.voice.mode === 'hands_free';
  const captions = session.messages
    .filter((message) => !firstEvent || BigInt(message.event_id) > BigInt(firstEvent))
    .slice(-2);
  const state = audio.muted ? 'muted' : active ? session.avatar : 'idle';

  function command(action: VoiceCommand, argument = '') {
    void run(() => native.voice(session.generation, action, argument));
  }

  const routeName = (name: string) =>
    t(
      name === 'speaker' || name === 'earpiece' || name === 'bluetooth' || name === 'wired'
        ? name
        : 'systemRoute',
    );
  const route = audio.routes.find((item) => item.id === audio.route);

  const controls = (
    <View style={{ gap: space.medium }}>
      {active || audio.muted ? (
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-evenly',
            gap: space.small,
          }}
        >
          <Action
            tone="surface"
            label={t(audio.muted ? 'unmute' : 'mute')}
            iconOnly
            icon={audio.muted ? MicOff : Mic}
            onPress={() => command(audio.muted ? 'unmute' : 'mute')}
          />
          <Action
            label={t('endCall')}
            tone="primary"
            icon={PhoneOff}
            onPress={end}
            style={{ flexShrink: 1 }}
          />
          <Action
            label={route ? routeName(route.name) : t('route')}
            iconOnly
            icon={Headphones}
            tone="surface"
            onPress={() => setRoutesOpen(true)}
            disabled={!audio.routes.length}
          />
        </View>
      ) : (
        <Action
          style={{ alignSelf: 'center', minHeight: size.bar, paddingHorizontal: space.section }}
          tone="primary"
          testID="start-call"
          label={t('startListening')}
          busy={busy}
          icon={Phone}
          onPress={() => command('hands_free')}
        />
      )}
    </View>
  );

  return (
    <Page
      title={home.machine.label}
      scroll={false}
      footer={controls}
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
          state={session.avatar}
          level={audio.level}
          visible={visible && !routesOpen}
          size={Math.min(width * 0.42, height * 0.3, size.thumbnail * 2)}
        />
        <Text variant="heading" accessibilityLiveRegion="polite" style={{ textAlign: 'center' }}>
          {t(state === 'idle' ? 'handsFree' : state)}
        </Text>
        {!audio.muted && (
          <Text variant="detail" tone="secondary" style={{ textAlign: 'center' }}>
            {t(active ? 'interruptHint' : 'speechConsent')}
          </Text>
        )}
        {captions.map((message) => (
          <Text
            key={message.event_id}
            variant="body"
            numberOfLines={5}
            tone={message.role === 'user' ? 'secondary' : 'ink'}
            style={{ textAlign: 'center' }}
          >
            {message.parts.map((item) => (item.kind === 'text' ? item.text : '')).join(' ')}
          </Text>
        ))}
      </ScrollView>
      {routesOpen && (
        <Sheet title={t('route')} dismiss={() => setRoutesOpen(false)}>
          {audio.routes.map((item) => (
            <Row
              key={item.id}
              title={routeName(item.name)}
              detail={item.id === audio.route ? t('selected') : undefined}
              onPress={() => {
                setRoutesOpen(false);
                command('route', item.id);
              }}
            />
          ))}
        </Sheet>
      )}
    </Page>
  );
}
