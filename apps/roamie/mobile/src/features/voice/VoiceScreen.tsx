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
import { useEffect, useMemo, useState } from 'react';
import { ScrollView, useWindowDimensions, View } from 'react-native';
import { RoamieAvatar } from '../../avatar/RoamieAvatar';
import { useAudio } from '../../bridge/audio';
import { native } from '../../bridge/client';
import { useCommand } from '../../bridge/operations';
import { recordingTime } from '../../bridge/recording';
import type { ActiveHome, VoiceCommand } from '../../bridge/types';
import { callInputLevel, recentCallCaptions, voiceCallStatus } from '../../bridge/voiceCall';
import { Action, Row } from '../../design/primitives/Action';
import { Page } from '../../design/primitives/Page';
import { Sheet } from '../../design/primitives/Sheet';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { isNarrowColumn, radius, size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { callLayout } from './callLayout';

export function VoiceScreen({
  home,
  callBoundary,
  onCallStart,
  visible,
  minimize,
  end,
}: {
  home: ActiveHome;
  callBoundary: { eventId?: string; startedAtMs?: number };
  onCallStart: () => void;
  visible: boolean;
  minimize: () => void;
  end: () => void;
}) {
  const { t } = useLanguage();
  const { width, height, fontScale } = useWindowDimensions();
  const [stageHeight, setStageHeight] = useState(() => height - size.bar * 3);
  const layout = callLayout(width, stageHeight, fontScale);
  const { session } = home;
  const { run, busy } = useCommand();
  const audio = useAudio();
  const [startingCall, setStartingCall] = useState<string>();
  const [openPanel, setOpenPanel] = useState<'privacy' | 'route'>();
  const status = voiceCallStatus(session, audio, startingCall === session.generation);
  const input = callInputLevel(session.generation, audio);
  const receiving =
    session.voice.capture.state === 'listening' && session.voice.capture.speech_detected;
  const starting = status === 'preparingMic';
  const time = status === 'listening' ? recordingTime(audio) : null;
  const avatarStage = starting || status === 'preparingVoice' ? 'waiting' : session.avatar;
  const liveAudio = status !== null && status !== 'muted';
  const avatarSize = status ? layout.avatarSize : layout.idleAvatarSize;
  const captionCount = status ? layout.captionCount : 0;
  const captions = useMemo(
    () =>
      recentCallCaptions(
        session.messages,
        callBoundary.eventId,
        captionCount,
        callBoundary.startedAtMs,
      ),
    [session.messages, callBoundary.eventId, captionCount, callBoundary.startedAtMs],
  );

  useEffect(() => {
    if (!status && openPanel === 'route') setOpenPanel(undefined);
  }, [status, openPanel]);

  // A command receipt says nothing about the order of the next session
  // snapshot and device event. Keep hangup available until one takes over.
  useEffect(() => {
    if (
      session.voice.mode === 'hands_free' ||
      audio.callGeneration === session.generation ||
      audio.error ||
      !visible
    )
      setStartingCall(undefined);
  }, [session.generation, session.voice.mode, audio.callGeneration, audio.error, visible]);

  function command(action: VoiceCommand, argument = '') {
    void run(() => native.voice(session.generation, action, argument));
  }

  function startCall() {
    void run(async () => {
      onCallStart();
      setStartingCall(session.generation);
      try {
        await native.voice(session.generation, 'hands_free', '');
      } catch (error) {
        setStartingCall(undefined);
        throw error;
      }
    });
  }

  const routeName = (name: string) =>
    t(
      name === 'speaker' || name === 'earpiece' || name === 'bluetooth' || name === 'wired'
        ? name
        : 'systemRoute',
    );
  const route = audio.routes.find((item) => item.id === audio.route);

  const compactEndCall = !!status && isNarrowColumn(width, fontScale);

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
          testID="call-mute"
          label={t(status === 'muted' ? 'unmute' : 'mute')}
          iconOnly
          icon={status === 'muted' ? MicOff : Mic}
          disabled={busy || starting}
          onPress={() => command(status === 'muted' ? 'unmute' : 'mute')}
        />
      )}
      <Action
        testID={status ? 'end-call' : 'start-call'}
        label={t(status ? 'endCall' : 'startCall')}
        tone="primary"
        icon={status ? PhoneOff : Phone}
        iconOnly={compactEndCall}
        onPress={status ? end : startCall}
        style={{
          minHeight: size.bar,
          minWidth: compactEndCall ? size.bar : undefined,
          flexShrink: 1,
          paddingHorizontal: compactEndCall ? 0 : status ? space.regular : space.section,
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
          testID="collapse-call"
          label={t('collapse')}
          onPress={minimize}
        />
      }
    >
      <ScrollView
        onLayout={({ nativeEvent }) => setStageHeight(nativeEvent.layout.height)}
        contentContainerStyle={{
          flexGrow: 1,
          alignItems: 'center',
          justifyContent: 'center',
          paddingHorizontal: space.regular,
          paddingVertical: layout.inset,
          gap: layout.gap,
        }}
      >
        {avatarSize > 0 && (
          <RoamieAvatar
            state={liveAudio ? avatarStage : 'idle'}
            level={liveAudio ? (status === 'speaking' ? audio.level : (input ?? 0)) : 0}
            visible={visible && !openPanel}
            size={avatarSize}
          />
        )}
        {status && (
          <View style={{ alignItems: 'center', gap: space.tiny }}>
            <Text
              variant="body"
              tone={time?.countdown ? 'danger' : 'secondary'}
              accessibilityLiveRegion="polite"
              style={{ textAlign: 'center' }}
              testID="call-status"
            >
              {time?.countdown
                ? t('utteranceRemaining', { count: time.seconds })
                : t(status === 'speaking' ? 'interruptHint' : status)}
            </Text>
            {liveAudio && input !== undefined && (
              <MicrophoneMeter level={input} receiving={receiving} />
            )}
          </View>
        )}
        {captions.map((caption) => (
          <Text
            key={caption.id}
            variant="body"
            numberOfLines={layout.captionLines}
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
      {status && openPanel === 'route' && (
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

function MicrophoneMeter({ level, receiving }: { level: number; receiving: boolean }) {
  const { colors, reduceMotion } = useTheme();
  const { t } = useLanguage();
  return (
    <View
      testID="call-microphone"
      style={{ flexDirection: 'row', alignItems: 'center', gap: space.snug }}
    >
      <Mic size={size.smallIcon} color={colors.live} />
      <Text variant="caption" tone="live" style={{ flexShrink: 1 }}>
        {t(receiving ? 'micReceiving' : 'micReady')}
      </Text>
      {!reduceMotion && (
        <View
          style={{
            width: size.action,
            height: space.snug,
            borderRadius: radius.round,
            backgroundColor: colors.liveSurface,
          }}
        >
          <View
            style={{
              width: `${Math.round(100 * Math.sqrt(level))}%`,
              height: space.snug,
              borderRadius: radius.round,
              backgroundColor: colors.live,
            }}
          />
        </View>
      )}
    </View>
  );
}
