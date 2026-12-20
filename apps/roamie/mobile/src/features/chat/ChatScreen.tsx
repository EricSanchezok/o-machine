// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import {
  Activity,
  ArrowDown,
  CircleStop,
  Copy,
  Menu,
  Mic,
  MicOff,
  MoreHorizontal,
  PhoneOff,
  Reply,
  RotateCw,
  Trash2,
  Volume2,
} from 'lucide-react-native';
import { useEffect, useRef, useState } from 'react';
import { FlatList, View } from 'react-native';
import { RoamieAvatar } from '../../avatar/RoamieAvatar';
import { useMuted } from '../../bridge/audio';
import { native, request } from '../../bridge/client';
import { useCommand } from '../../bridge/operations';
import type { ActiveHome, DevicePreferences, Message, Part, Turn } from '../../bridge/types';
import { Action, Row } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { Page, Sheet } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { radius, size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { Composer } from './Composer';
import { MessageBody, textOf } from './MessageBody';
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
  const editor = useEditor(generation, null);
  const [selected, select] = useState<Message>();
  const [following, follow] = useState(true);
  const [hasEarlier, setHasEarlier] = useState(true);
  const list = useRef<FlatList<Message>>(null);
  const muted = useMuted();
  const calling = session.voice.mode === 'hands_free' || muted;
  const activeBots = bots.filter((bot) => bot.status === 'running');
  const progressCount = turns.length + activeBots.length;
  const status =
    environment.network === 'offline'
      ? 'offline'
      : environment.data === 'disconnected'
        ? 'reconnecting'
        : environment.data === 'connected' && session.history.synchronization !== 'current'
          ? 'awaitingSync'
          : environment.data;
  const shown = new Map(messages.map((message) => [message.event_id, textOf(message.parts)]));
  const quote = (id: string | null) =>
    id ? shown.get(id)?.slice(0, 160) || t('missingQuote') : undefined;
  const scrollToEnd = () => list.current?.scrollToEnd({ animated: false });
  const oldest = session.history.oldest_loaded_event_id;
  const [referenced, setReferenced] = useState<Message>();
  const index = target ? messages.findIndex((message) => message.event_id === target) : -1;
  useEffect(() => {
    if (!visible || !target) return;
    if (index >= 0) {
      follow(index === messages.length - 1);
      setReferenced(undefined);
      const frame = requestAnimationFrame(() => {
        list.current?.scrollToIndex({ index, animated: false, viewPosition: 0.35 });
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
        if (value) setReferenced(value);
        else showDialog(t('notificationUnavailable'));
      })
      .catch(() => {
        if (current) showDialog(t('notificationCheck'));
      })
      .finally(() => {
        if (current) targetHandled();
      });
    return () => {
      current = false;
    };
  }, [visible, target, targetHandled, generation, index, messages.length, showDialog, t]);
  function earlier() {
    if (!oldest) return;
    follow(false);
    void run(async () =>
      setHasEarlier((await request(generation, 'earlier_messages', { before: oldest })) > 0),
    );
  }

  return (
    <Page scroll={false}>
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
          label={machine.display_name}
          onPress={details}
          style={{ flexShrink: 1, gap: space.hair, paddingHorizontal: space.small }}
        >
          <View style={{ alignItems: 'center', flexShrink: 1 }}>
            <RoamieAvatar state={avatar} size={54} visible={visible && !selected} />
            <Text variant="action" numberOfLines={1}>
              {machine.display_name}
            </Text>
            {status !== 'connected' && (
              <Text tone="secondary" variant="caption">
                {t(status)}
              </Text>
            )}
          </View>
        </Action>
        <Action label={t('more')} iconOnly icon={MoreHorizontal} tone="surface" onPress={details} />
      </View>
      <View style={{ flex: 1 }}>
        <FlatList
          ref={list}
          data={messages}
          onScrollToIndexFailed={({ index }) => setReferenced(messages[index])}
          keyExtractor={(item) => item.event_id}
          keyboardShouldPersistTaps="handled"
          keyboardDismissMode="on-drag"
          onContentSizeChange={() => {
            if (following) scrollToEnd();
          }}
          onLayout={() => {
            if (following) scrollToEnd();
          }}
          maintainVisibleContentPosition={{ minIndexForVisible: 0 }}
          onScroll={({ nativeEvent: { contentOffset, layoutMeasurement, contentSize } }) =>
            follow(contentSize.height - layoutMeasurement.height - contentOffset.y < size.bar)
          }
          contentContainerStyle={{
            paddingHorizontal: space.large,
            paddingVertical: space.regular,
            flexGrow: 1,
            gap: space.medium,
          }}
          ListHeaderComponent={
            hasEarlier && oldest && messages.length >= 30 ? (
              <Action label={t('earlier')} busy={busy} onPress={earlier} />
            ) : null
          }
          ListEmptyComponent={
            !pending.length ? (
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
              <MessageBody
                generation={generation}
                user={item.role === 'user'}
                parts={item.parts}
                interrupted={item.interrupted}
                quote={quote(item.reply_to)}
                open={() => select(item)}
              />
              {turns
                .filter((turn) => turn.trigger_event_ids.includes(item.event_id))
                .map((turn) => (
                  <Progress key={turn.turn_id} turn={turn} generation={generation} />
                ))}
            </View>
          )}
          ListFooterComponent={
            <View style={{ gap: space.medium }}>
              {pending.map(({ message, delivery }) => {
                const id = message.local_message_id;
                const parts: Part[] = message.content.text
                  ? [{ kind: 'text', text: message.content.text }]
                  : [];
                for (const item of message.content.attachments) {
                  parts.push(
                    item.state === 'uploaded'
                      ? { kind: 'blob', blob: item.blob }
                      : { kind: 'text', text: t('attachment') },
                  );
                }
                return (
                  <View key={id} style={{ gap: space.tiny }}>
                    <MessageBody
                      user
                      generation={generation}
                      parts={parts}
                      quote={quote(message.reply_to)}
                    />
                    <View
                      style={{
                        flexDirection: 'row',
                        alignItems: 'center',
                        justifyContent: 'flex-end',
                      }}
                    >
                      <Text
                        variant="caption"
                        tone={delivery.state === 'rejected' ? 'danger' : 'secondary'}
                      >
                        {t(delivery.state)}
                      </Text>
                      {(delivery.state === 'queued' || delivery.state === 'rejected') && (
                        <Action
                          icon={Trash2}
                          iconOnly
                          label={t('discard')}
                          onPress={() =>
                            showDialog(t('discard'), t('discardMessage'), [
                              { text: t('cancel'), style: 'cancel' },
                              {
                                text: t('discard'),
                                style: 'destructive',
                                onPress: () =>
                                  run(() =>
                                    request(generation, 'discard_message', { message: id }),
                                  ),
                              },
                            ])
                          }
                        />
                      )}
                    </View>
                    {uploads
                      .filter((upload) => upload.message === id)
                      .map((upload) =>
                        upload.error ? (
                          <Action
                            key={upload.attachment}
                            icon={RotateCw}
                            tone="surface"
                            label={t('retryUpload')}
                            onPress={() =>
                              run(() =>
                                request(generation, 'retry_upload', {
                                  message: id,
                                  attachment: upload.attachment,
                                }),
                              )
                            }
                          />
                        ) : (
                          <Text key={upload.attachment} variant="caption" tone="secondary">
                            {t('progress', {
                              percent: Math.floor((100 * upload.bytes) / Math.max(upload.total, 1)),
                            })}
                          </Text>
                        ),
                      )}
                  </View>
                );
              })}
            </View>
          }
        />
        {!following && (
          <Action
            label={t('latest')}
            icon={ArrowDown}
            iconOnly
            tone="surface"
            style={{ position: 'absolute', bottom: space.small, right: space.large }}
            onPress={() => {
              follow(true);
              scrollToEnd();
            }}
          />
        )}
      </View>
      {progressCount > 0 && (
        <Action
          label={t('activeCount', { count: progressCount })}
          icon={Activity}
          tone="surface"
          style={{ alignSelf: 'center' }}
          onPress={activity}
        />
      )}
      {calling && (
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
        generation={generation}
        control={machine.control}
        quote={quote(editor.replyTo)}
        placeholder={t('ask', { name: machine.display_name })}
        voice={voice}
        playing={!calling && session.voice.playback.state === 'playing'}
        voiceInput={machine.control && !calling ? preferences.voiceInput : undefined}
      />
      {referenced && (
        <Sheet title={t('main')} dismiss={() => setReferenced(undefined)}>
          <MessageBody
            generation={generation}
            user={referenced.role === 'user'}
            parts={referenced.parts}
            interrupted={referenced.interrupted}
            open={() => {
              select(referenced);
              setReferenced(undefined);
            }}
          />
          <Action
            label={t('reply')}
            icon={Reply}
            tone="primary"
            onPress={() => {
              editor.reply(referenced.event_id);
              setReferenced(undefined);
            }}
          />
        </Sheet>
      )}
      {selected && (
        <Sheet title={t('more')} dismiss={() => select(undefined)}>
          <Row
            icon={Reply}
            title={t('reply')}
            onPress={() => {
              editor.reply(selected.event_id);
              select(undefined);
            }}
          />
          <Row
            icon={Copy}
            title={t('copyMessage')}
            onPress={() => {
              select(undefined);
              void run(() => native.copyText(textOf(selected.parts)));
            }}
          />
          {machine.control && selected.role === 'assistant' && (
            <Row
              icon={Volume2}
              title={t('readAloud')}
              onPress={() => {
                select(undefined);
                void run(() => native.voice(generation, 'read', selected.event_id));
              }}
            />
          )}
        </Sheet>
      )}
    </Page>
  );
}

export function Progress({ turn, generation }: { turn: Turn; generation: string }) {
  const showDialog = useDialog();
  const { t } = useLanguage();
  const { colors } = useTheme();
  const [expanded, expand] = useState(false);
  const { run, busy } = useCommand();
  return (
    <View style={{ backgroundColor: colors.raised, borderRadius: radius.medium }}>
      <Row
        icon={Activity}
        title={t('turn', { id: turn.turn_id })}
        detail={t('stepCount', { count: turn.steps.length })}
        accessibilityState={{ expanded }}
        onPress={() => expand(!expanded)}
      />
      {expanded && (
        <>
          {turn.steps.map((step, i) => (
            <Text
              // biome-ignore lint/suspicious/noArrayIndexKey: repeated steps have no ID and are append-only.
              key={step + '-' + i}
              variant="detail"
              style={{ paddingHorizontal: space.regular }}
            >
              {t(step)}
            </Text>
          ))}
          <Action
            icon={CircleStop}
            tone="danger"
            busy={busy}
            label={t('stop')}
            onPress={() =>
              showDialog(t('stopTurn'), t('stopWarning'), [
                { text: t('cancel'), style: 'cancel' },
                {
                  text: t('stop'),
                  style: 'destructive',
                  onPress: () =>
                    run(() => request(generation, 'cancel_turn', { turn_id: turn.turn_id })),
                },
              ])
            }
          />
        </>
      )}
    </View>
  );
}
