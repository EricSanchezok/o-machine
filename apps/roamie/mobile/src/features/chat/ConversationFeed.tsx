// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Copy from 'lucide-react-native/icons/copy';
import Reply from 'lucide-react-native/icons/reply';
import { memo, useEffect, useMemo, useState } from 'react';
import { FlatList, Keyboard, View } from 'react-native';
import Animated, { FadeInDown, useSharedValue } from 'react-native-reanimated';
import { native, request } from '../../bridge/client';
import { useCommand } from '../../bridge/operations';
import type { ActiveHome } from '../../bridge/types';
import { Action } from '../../design/primitives/Action';
import { EdgeFade } from '../../design/primitives/EdgeFade';
import { useKeyboardLayout } from '../../design/primitives/keyboard';
import { Sheet } from '../../design/primitives/Sheet';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { motion, size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { conversationClock } from '../../i18n/locale';
import { ConversationHeader } from './ConversationHeader';
import { conversationStatus } from './connection';
import { HistoryBoundary } from './messages/HistoryBoundary';
import { JumpToLatest } from './messages/JumpToLatest';
import { MessageBody } from './messages/MessageBody';
import type { MessageSelection, SelectedMessagePhoto } from './messages/MessageGesture';
import { MessageMenu } from './messages/MessageMenu';
import { TimestampRow } from './messages/MessageTime';
import { PendingMessage } from './messages/PendingMessage';
import { ReplyIndicator } from './messages/ReplyIndicator';
import type { ConversationRow } from './timeline/conversation';
import { visibleAnswer } from './timeline/messageParts';
import { messageText, type quoteLookup } from './timeline/messageText';
import { useArrivals } from './timeline/useArrivals';
import type { useConversationList } from './timeline/useConversationList';
import type { useMessageTarget } from './timeline/useMessageTarget';
export type ConversationProps = {
  home: ActiveHome;
  visible: boolean;
  menu: () => void;
  details: () => void;
  activity: () => void;
  voice: () => void;
};

type FeedProps = ConversationProps & {
  openPhoto: (selection: SelectedMessagePhoto) => void;
  preview?: SelectedMessagePhoto;
  preparingReply: boolean;
  viewport: ReturnType<typeof useConversationList<ConversationRow>>;
  navigation: ReturnType<typeof useMessageTarget>;
  quote: ReturnType<typeof quoteLookup>;
  reply?: (eventId: string) => void;
};

// Keep typing local to the editor. A keypress cannot recreate detectors,
// parse Markdown again or interrupt a drag on an unchanged conversation.
export const ConversationFeed = memo(function ConversationFeed({
  home,
  visible,
  navigation,
  menu,
  details,
  activity,
  voice,
  viewport,
  preparingReply,
  openPhoto,
  preview,
  quote,
  reply,
}: FeedProps) {
  const { session, machine } = home;
  const { generation, history } = session;
  const { t, language } = useLanguage();
  const { reduceMotion } = useTheme();
  const { constrained } = useKeyboardLayout();
  const { run, busy } = useCommand();
  const status = conversationStatus(session);
  const earlierPage = history.earlier_page;
  const first = session.messages[0];
  const [requestedHistory, setRequestedHistory] = useState(false);
  const clock = useMemo(() => conversationClock(language), [language]);
  const { rows, newestFirst, following, showJump, pause, goToLatest, events } = viewport;
  const {
    frame,
    eventId: target,
    locate,
    destination,
    referenced,
    dismiss,
    highlight,
    onScrollToIndexFailed,
  } = navigation;
  const [headerHeight, setHeaderHeight] = useState<number>(size.action + space.regular);
  const [selection, setSelection] = useState<MessageSelection>();
  const [returnEvent, setReturnEvent] = useState<string>();
  useEffect(() => {
    if (following || !visible) setReturnEvent(undefined);
  }, [following, visible]);
  const canReturn =
    returnEvent && session.messages.some((message) => message.event_id === returnEvent);

  const jumpInHeader =
    (showJump || !!canReturn) &&
    rows.some(
      (row) =>
        row.kind === 'message' && visibleAnswer(viewport.visibleKeys, row.key, row.message.parts),
    );
  const jump =
    showJump || canReturn ? (
      <JumpToLatest inHeader={jumpInHeader} returnToReply={!!canReturn} onPress={resumeReading} />
    ) : null;
  const timeOffset = useSharedValue(0);
  const showing = visible && !constrained;
  const live = showing && status === 'connected';
  const reading = showing && !target && !selection && !referenced && !preview;
  const arrivals = useArrivals(live && following && !reduceMotion ? rows : undefined);

  function select(value: MessageSelection) {
    Keyboard.dismiss();
    setSelection(value);
  }
  function locateQuote(eventId: string | null, origin?: string) {
    if (!eventId) return undefined;
    return () => {
      // When reading older pages, offer a way back to the reply. Looking up
      // an unloaded event opens a sheet and leaves the reading position alone.
      const loaded = session.messages.some((message) => message.event_id === eventId);
      setReturnEvent(!following && loaded ? origin : undefined);
      locate(eventId);
    };
  }
  function resumeReading() {
    if (canReturn) locate(returnEvent);
    else goToLatest(!reduceMotion);
    setReturnEvent(undefined);
  }
  function earlier() {
    if (!earlierPage) return;
    pause();
    setRequestedHistory(true);
    void run(() => request(generation, 'earlier_messages', earlierPage));
  }

  // Keep the outer cursor and its date together. Removing either from the
  // first cell can clamp the inverted viewport before older cells mount.
  // After eviction a pinned voice reply or echo can also precede a real gap.
  const gap =
    earlierPage?.before && earlierPage.before !== first?.event_id ? earlierPage.before : null;
  const boundary =
    earlierPage || requestedHistory ? (
      <HistoryBoundary atStart={!earlierPage} loading={busy} loadEarlier={earlier} />
    ) : null;
  function dateLabel(timestamp: number) {
    return (
      <Text
        tone="secondary"
        variant="caption"
        style={{ alignSelf: 'center', marginVertical: space.small }}
      >
        {clock.group(timestamp)}
      </Text>
    );
  }
  function renderRow({ item }: { item: ConversationRow }) {
    const message = item.kind === 'message' ? item.message : undefined;
    const entering = arrivals.has(item.key);
    return (
      <Animated.View entering={entering ? FadeInDown.duration(motion.reveal) : undefined}>
        {message && gap === message.event_id && boundary}
        {item.kind === 'message' &&
          item.showDate &&
          item.message !== first &&
          dateLabel(item.message.created_at_ms)}
        <TimestampRow offset={timeOffset}>
          {item.kind === 'pending' ? (
            <PendingMessage
              generation={generation}
              row={item.pending}
              quote={quote(item.pending.replyTo)}
              locateQuote={locateQuote(item.pending.replyTo)}
            />
          ) : (
            <View ref={target === item.message.event_id ? destination : undefined}>
              <MessageBody
                generation={generation}
                user={item.message.role === 'user'}
                inViewport={reading && viewport.visibleKeys.has(item.key)}
                connected={live}
                parts={item.message.parts}
                interrupted={item.message.interrupted}
                quote={quote(item.quoteId)}
                locateQuote={locateQuote(item.quoteId, item.message.event_id)}
                interaction={{
                  message: item.message,
                  reply,
                  select,
                  timeOffset,
                  openPhoto,
                  liftedPhoto:
                    preview?.origin && preview.eventId === item.message.event_id
                      ? preview.index
                      : undefined,
                  time: clock.time(item.message.created_at_ms),
                  highlighted: highlight === item.message.event_id,
                }}
              />
              {item.replyFailed && status === 'connected' && (
                <ReplyIndicator state="failed" open={activity} />
              )}
            </View>
          )}
        </TimestampRow>
      </Animated.View>
    );
  }
  return (
    <>
      <View ref={frame} style={{ flex: 1, display: constrained ? 'none' : 'flex' }}>
        <FlatList
          inverted
          data={newestFirst}
          keyExtractor={(item) => item.key}
          renderItem={renderRow}
          onScrollToIndexFailed={onScrollToIndexFailed}
          keyboardShouldPersistTaps="handled"
          keyboardDismissMode="on-drag"
          showsVerticalScrollIndicator={false}
          {...events}
          onScrollBeginDrag={() => {
            if (target) dismiss();
            setReturnEvent(undefined);
            pause();
          }}
          contentContainerStyle={{
            flexGrow: 1,
            justifyContent: 'flex-end',
            paddingHorizontal: space.regular,
            paddingBottom: headerHeight + space.small,
            paddingTop: space.regular,
            gap: space.small,
          }}
          // The header of this inverted list stays below every delivered and pending row.
          ListHeaderComponent={
            preparingReply && status === 'connected' ? (
              <ReplyIndicator state={reading ? 'working' : 'paused'} open={activity} />
            ) : null
          }
          ListFooterComponent={
            first || earlierPage ? (
              <View>
                {!gap && boundary}
                {first && dateLabel(first.created_at_ms)}
              </View>
            ) : null
          }
          ListEmptyComponent={
            !earlierPage ? (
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
        />
        <EdgeFade edge="top" height={headerHeight + space.medium} />
        <EdgeFade edge="bottom" height={space.section} />
        <ConversationHeader
          home={home}
          menu={menu}
          details={details}
          voice={voice}
          measured={setHeaderHeight}
          navigation={jumpInHeader && jump}
          visible={visible && !selection && !referenced}
        />
        {!jumpInHeader && jump}
      </View>
      {visible && referenced && (
        <Sheet title={t('quote')} dismiss={dismiss}>
          <MessageBody
            generation={generation}
            user={referenced.role === 'user'}
            parts={referenced.parts}
            interrupted={referenced.interrupted}
          />
          {reply && (
            <Action
              label={t('reply')}
              icon={Reply}
              tone="primary"
              onPress={() => {
                reply(referenced.event_id);
                dismiss();
              }}
            />
          )}
          {!!messageText(referenced.parts) && (
            <Action
              label={t('copyMessage')}
              icon={Copy}
              onPress={() => run(() => native.copyText(messageText(referenced.parts)))}
            />
          )}
        </Sheet>
      )}
      {visible && selection && (
        <MessageMenu
          selection={selection}
          generation={generation}
          control={machine.control}
          reply={reply}
          dismiss={() => setSelection(undefined)}
        />
      )}
    </>
  );
});
