// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Activity from 'lucide-react-native/icons/activity';
import ArrowDown from 'lucide-react-native/icons/arrow-down';
import Copy from 'lucide-react-native/icons/copy';
import MoreHorizontal from 'lucide-react-native/icons/ellipsis';
import Menu from 'lucide-react-native/icons/menu';
import Mic from 'lucide-react-native/icons/mic';
import MicOff from 'lucide-react-native/icons/mic-off';
import PhoneOff from 'lucide-react-native/icons/phone-off';
import Reply from 'lucide-react-native/icons/reply';
import Volume2 from 'lucide-react-native/icons/volume-2';
import { useEffect, useMemo, useState } from 'react';
import { FlatList, View } from 'react-native';
import { RoamieAvatar } from '../../avatar/RoamieAvatar';
import { useMuted } from '../../bridge/audio';
import { native, request } from '../../bridge/client';
import { useCommand } from '../../bridge/operations';
import type { ActiveHome, DevicePreferences, Message, Session } from '../../bridge/types';
import { Action, Row } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { Page, Sheet, useKeyboardLayout } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { Composer } from './Composer';
import { MessageBody } from './MessageBody';
import { messageText, quoteLookup } from './messageText';
import { outboxRows } from './outbox';
import { PendingMessage } from './PendingMessage';
import { TurnDetails } from './TurnDetails';
import { placeTurns } from './turns';
import { useConversationList } from './useConversationList';
import { useEditor } from './useEditor';

type ChatProps = {
  home: ActiveHome;
  visible: boolean;
  target?: string;
  targetHandled: () => void;
  preferences: DevicePreferences;
  menu: () => void;
  details: () => void;
  activity: () => void;
  voice: () => void;
};

function conversationStatus({ environment, history }: Session) {
  if (environment.network === 'offline') return 'offline';
  if (environment.data === 'disconnected') return 'reconnecting';
  if (environment.data === 'connected' && history.synchronization !== 'current')
    return 'awaitingSync';
  return environment.data;
}

export function ChatScreen({
  home,
  visible,
  target,
  targetHandled,
  preferences,
  menu,
  details,
  activity,
  voice,
}: ChatProps) {
  const { session, machine, bots, uploads } = home;
  const { generation, avatar, environment, messages, pending, turns } = session;
  const { t } = useLanguage();
  const showDialog = useDialog();
  const { run, busy } = useCommand();
  const editor = useEditor(home.active, null);
  const [selectedMessage, setSelectedMessage] = useState<Message>();
  const { list, newestFirst, following, pause, anchorDetails, goToLatest, events } =
    useConversationList(messages);
  const muted = useMuted();
  const { visible: keyboard, compact, constrained } = useKeyboardLayout();
  const calling = session.voice.mode === 'hands_free' || muted;
  const activeBots = bots.filter((bot) => bot.status === 'running');
  const progressCount = turns.length + activeBots.length;
  const turnPlacements = placeTurns(session);
  const { rows: pendingRows } = outboxRows(pending, uploads);
  const status = conversationStatus(session);
  const quote = useMemo(() => quoteLookup(messages, t('missingQuote')), [messages, t]);
  const earlierPage = session.history.earlier_page;
  const [referencedMessage, setReferencedMessage] = useState<Message>();
  const index = target ? newestFirst.findIndex((message) => message.event_id === target) : -1;
  useEffect(() => {
    if (!visible || !target) return;
    if (index >= 0) {
      if (index > 0) pause();
      setReferencedMessage(undefined);
      const frame = requestAnimationFrame(() => {
        if (index === 0) goToLatest();
        else list.current?.scrollToIndex({ index, animated: false, viewPosition: 0.65 });
        targetHandled();
      });
      return () => cancelAnimationFrame(frame);
    }
    // An older reply may be outside the current window. Reuse the same
    // channel-scoped lookup as a quote, without unbounded paging on launch.
    let current = true;
    void request(generation, 'quote', { event_id: target })
      .then((value) => {
        if (!current) return;
        if (value) setReferencedMessage(value);
        else showDialog(t('destinationUnavailable'));
      })
      .catch(() => {
        if (current) showDialog(t('destinationCheck'));
      })
      .finally(() => {
        if (current) targetHandled();
      });
    return () => {
      current = false;
    };
  }, [visible, target, targetHandled, generation, index, pause, goToLatest, showDialog, t, list]);
  function earlier() {
    if (!earlierPage) return;
    pause();
    void run(() => request(generation, 'earlier_messages', earlierPage));
  }
  const loadEarlier = <Action label={t('earlier')} busy={busy} onPress={earlier} />;

  return (
    <Page
      scroll={false}
      title={
        constrained
          ? [
              machine.label,
              status !== 'connected' && t(status),
              calling && t(muted ? 'muted' : 'handsFree'),
            ]
              .filter(Boolean)
              .join(' · ')
          : undefined
      }
    >
      {!constrained && (
        <View
          style={{
            paddingHorizontal: space.medium,
            paddingVertical: space.tiny,
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'space-between',
          }}
        >
          <Action
            label={t('menu')}
            iconOnly
            icon={Menu}
            tone="surface"
            onPress={menu}
            testID="menu"
          />
          <Action
            label={status === 'connected' ? machine.label : [machine.label, t(status)].join(', ')}
            onPress={details}
            style={{ flexShrink: 1, gap: space.hair, paddingHorizontal: space.small }}
          >
            <View style={{ alignItems: 'center', flexShrink: 1 }}>
              {!keyboard && !compact && (
                <RoamieAvatar state={avatar} size={54} visible={visible && !selectedMessage} />
              )}
              <Text variant="action" numberOfLines={1} ellipsizeMode="middle">
                {machine.label}
              </Text>
              {status !== 'connected' && (
                <Text tone="secondary" variant="caption">
                  {t(status)}
                </Text>
              )}
            </View>
          </Action>
          {keyboard && progressCount > 0 ? (
            <Action
              label={t('activeCount', { count: progressCount })}
              iconOnly
              icon={Activity}
              tone="surface"
              onPress={activity}
            />
          ) : (
            <Action
              label={t('more')}
              iconOnly
              icon={MoreHorizontal}
              tone="surface"
              onPress={details}
            />
          )}
        </View>
      )}
      <View style={{ flex: 1, display: constrained ? 'none' : 'flex' }}>
        <FlatList
          ref={list}
          inverted
          data={newestFirst}
          onScrollToIndexFailed={({ index }) => setReferencedMessage(newestFirst[index])}
          keyExtractor={(item) => item.event_id}
          keyboardShouldPersistTaps="handled"
          keyboardDismissMode="on-drag"
          {...events}
          contentContainerStyle={{
            paddingHorizontal: space.large,
            paddingVertical: space.regular,
            flexGrow: 1,
            justifyContent: 'flex-end',
            gap: space.medium,
          }}
          ListEmptyComponent={
            !pending.length && !earlierPage ? (
              <View
                style={{
                  justifyContent: 'center',
                  flex: 1,
                  alignItems: 'center',
                  paddingBottom: space.hero,
                }}
              >
                <Text variant="heading" tone="secondary" style={{ textAlign: 'center' }}>
                  {t(
                    status === 'connected'
                      ? 'sayHello'
                      : status === 'offline'
                        ? 'offlineNote'
                        : 'connectingNote',
                  )}
                </Text>
              </View>
            ) : null
          }
          renderItem={({ item }) => (
            <View style={{ gap: space.tiny }}>
              {earlierPage?.before === item.event_id && loadEarlier}
              <MessageBody
                generation={generation}
                user={item.role === 'user'}
                parts={item.parts}
                interrupted={item.interrupted}
                quote={quote(item.reply_to)}
                open={() => setSelectedMessage(item)}
              />
              {turnPlacements
                .filter(({ anchor }) => anchor === item.event_id)
                .map((placement) => (
                  <TurnDetails
                    key={placement.turn.turn_id}
                    placement={placement}
                    generation={generation}
                    onToggle={anchorDetails}
                  />
                ))}
            </View>
          )}
          ListHeaderComponent={
            <View style={{ gap: space.medium }}>
              {earlierPage?.before === null && loadEarlier}
              {pendingRows.map((row) => (
                <PendingMessage
                  key={row.id}
                  row={row}
                  generation={generation}
                  quote={quote(row.replyTo)}
                />
              ))}
            </View>
          }
        />
        {!following && keyboard && (
          <Action
            label={t('latest')}
            icon={ArrowDown}
            iconOnly
            tone="surface"
            style={{ position: 'absolute', bottom: space.small, right: space.large }}
            onPress={goToLatest}
          />
        )}
      </View>
      {!keyboard && (progressCount > 0 || !following) && (
        <View
          style={{
            flexDirection: 'row',
            alignItems: 'center',
            justifyContent: 'center',
            gap: space.small,
            paddingHorizontal: space.medium,
          }}
        >
          {progressCount > 0 && (
            <Action
              label={t('activeCount', { count: progressCount })}
              icon={Activity}
              tone="surface"
              style={{ flexShrink: 1 }}
              onPress={activity}
            />
          )}
          {!following && (
            <Action
              label={t('latest')}
              icon={ArrowDown}
              iconOnly={progressCount > 0}
              tone="surface"
              onPress={goToLatest}
            />
          )}
        </View>
      )}
      {calling && !constrained && (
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
            onPress={() => run(() => native.voice(generation, muted ? 'unmute' : 'mute', ''))}
          />
          <Action
            tone="surface"
            style={{ flex: 1 }}
            label={t(muted ? 'muted' : avatar === 'idle' ? 'handsFree' : avatar)}
            onPress={voice}
          />
          <Action
            label={t('endCall')}
            iconOnly
            icon={PhoneOff}
            tone="danger"
            onPress={() => run(() => native.voice(generation, 'stop', ''))}
          />
        </View>
      )}
      <Composer
        {...editor}
        bot={null}
        canSubmit
        generation={generation}
        control={machine.control}
        quote={quote(editor.replyTo)}
        submitted={goToLatest}
        placeholder={t('ask', { name: machine.label })}
        voice={machine.control ? voice : undefined}
        playing={!calling && session.voice.playback.state === 'playing'}
        recordingOptions={
          machine.control && !calling
            ? {
                input: preferences.voiceInput,
                capture: session.voice.capture,
                microphonePermitted: environment.device.voice.microphone_permitted,
              }
            : undefined
        }
      />
      {referencedMessage && (
        <Sheet title={t('main')} dismiss={() => setReferencedMessage(undefined)}>
          <MessageBody
            generation={generation}
            user={referencedMessage.role === 'user'}
            parts={referencedMessage.parts}
            interrupted={referencedMessage.interrupted}
            open={() => {
              setSelectedMessage(referencedMessage);
              setReferencedMessage(undefined);
            }}
          />
          <Action
            label={t('reply')}
            icon={Reply}
            tone="primary"
            onPress={() => {
              editor.reply(referencedMessage.event_id);
              setReferencedMessage(undefined);
            }}
          />
        </Sheet>
      )}
      {selectedMessage && (
        <Sheet title={t('more')} dismiss={() => setSelectedMessage(undefined)}>
          <Row
            icon={Reply}
            title={t('reply')}
            onPress={() => {
              editor.reply(selectedMessage.event_id);
              setSelectedMessage(undefined);
            }}
          />
          <Row
            icon={Copy}
            title={t('copyMessage')}
            onPress={() => {
              setSelectedMessage(undefined);
              void run(() => native.copyText(messageText(selectedMessage.parts)));
            }}
          />
          {machine.control && selectedMessage.role === 'assistant' && (
            <Row
              icon={Volume2}
              title={t('readAloud')}
              onPress={() => {
                setSelectedMessage(undefined);
                void run(() => native.voice(generation, 'read', selectedMessage.event_id));
              }}
            />
          )}
        </Sheet>
      )}
    </Page>
  );
}
