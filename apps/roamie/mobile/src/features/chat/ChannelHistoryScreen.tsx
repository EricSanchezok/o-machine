// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Check from 'lucide-react-native/icons/check';
import Copy from 'lucide-react-native/icons/copy';
import RefreshCw from 'lucide-react-native/icons/refresh-cw';
import { useEffect, useMemo, useState } from 'react';
import { FlatList, View } from 'react-native';
import { request } from '../../bridge/client';
import { failureTitle } from '../../bridge/failure';
import { useCopyText } from '../../bridge/operations';
import type { Message } from '../../bridge/types';
import { Action } from '../../design/primitives/Action';
import { EdgeFade } from '../../design/primitives/EdgeFade';
import { Page } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { conversationClock } from '../../i18n/locale';
import { AnswerDestination } from './messages/answers/InteractiveAnswer';
import { HistoryBoundary } from './messages/HistoryBoundary';
import { JumpToLatest } from './messages/JumpToLatest';
import { MessageBody } from './messages/MessageBody';
import { visibleAnswer } from './timeline/messageParts';
import { quoteLookup } from './timeline/messageText';
import { useConversationList } from './timeline/useConversationList';

type Props = {
  generation: string;
  connected: boolean;
  visible: boolean;
  sourceId: string;
  title?: string;
  back: () => void;
};

type ChannelPage = { before: string | null; messages: Message[] };

export function ChannelHistoryScreen({
  generation,
  sourceId,
  title,
  visible,
  connected,
  back,
}: Props) {
  const { t, language } = useLanguage();
  const { copied, copy } = useCopyText(sourceId);
  const { reduceMotion } = useTheme();
  const destination = useMemo(
    () => ({ thread: `channel/${sourceId}`, active: visible }),
    [sourceId, visible],
  );
  // The route is scoped to a pairing and source. Keep the last successful
  // page while a connection rotates or a refresh is outstanding.
  const latestPage: ChannelPage = { before: null, messages: [] };
  const [history, setHistory] = useState({ ...latestPage, loadedEarlier: false });
  const [pending, setPending] = useState<ChannelPage | null>(history);
  const [error, setError] = useState<unknown>();
  const { messages, before } = history;
  const loading = !!pending && connected && visible && !error;
  useEffect(() => {
    if (!visible || !connected || !pending) return;
    let active = true;
    setError(undefined);
    void request(generation, 'channel_history', { source_id: sourceId, before: pending.before })
      .then((page) => {
        if (!active) return;
        setHistory({
          before: page.next_before,
          messages: page.messages.concat(pending.messages),
          loadedEarlier: pending.before !== null,
        });
        setPending(null);
      })
      .catch((failure) => {
        if (active) setError(failure);
      });
    return () => {
      active = false;
    };
  }, [generation, sourceId, visible, connected, pending]);
  const quote = useMemo(() => quoteLookup(messages, t), [messages, t]);
  const clock = useMemo(() => conversationClock(language), [language]);
  const { newestFirst, visibleKeys, events, showJump, pause, goToLatest } =
    useConversationList(messages);

  const jumpInHeader =
    showJump && messages.some((item) => visibleAnswer(visibleKeys, item.event_id, item.parts));
  const jump = showJump && (
    <JumpToLatest inHeader={jumpInHeader} onPress={() => goToLatest(!reduceMotion)} />
  );
  function refresh() {
    goToLatest();
    setPending(latestPage);
  }

  function historyStart() {
    if (!connected) return messages.length ? null : <Text tone="secondary">{t('offline')}</Text>;
    if (error && pending) {
      return (
        <View style={{ gap: space.small }}>
          <Text tone="danger">{t(failureTitle(error))}</Text>
          <Action label={t('retry')} onPress={() => setPending({ ...pending })} />
        </View>
      );
    }
    if (!messages.length) {
      return <Text tone="secondary">{t(loading ? 'loading' : 'empty')}</Text>;
    }
    if (!before && !history.loadedEarlier) return null;
    return (
      <HistoryBoundary
        atStart={!before}
        loading={loading}
        loadEarlier={() => {
          if (!before) return;
          pause();
          setPending(history);
        }}
      />
    );
  }

  return (
    <Page
      title={title ?? t('channel')}
      back={back}
      scroll={false}
      action={
        <View style={{ flexDirection: 'row' }}>
          {jumpInHeader && jump}
          <Action iconOnly icon={copied ? Check : Copy} label={t('copyChannelId')} onPress={copy} />
          <Action
            iconOnly
            icon={RefreshCw}
            label={t('refresh')}
            busy={loading}
            disabled={!connected}
            onPress={refresh}
          />
        </View>
      }
    >
      <Text
        tone="secondary"
        variant="caption"
        style={{ textAlign: 'center', paddingHorizontal: space.regular }}
      >
        {t('readOnly')}
      </Text>
      <View style={{ flex: 1 }}>
        <AnswerDestination value={destination}>
          <FlatList
            showsVerticalScrollIndicator={false}
            inverted
            data={newestFirst}
            keyExtractor={(message) => message.event_id}
            {...events}
            contentContainerStyle={{
              paddingHorizontal: space.regular,
              paddingVertical: space.regular,
              flexGrow: 1,
              justifyContent: 'flex-end',
              gap: space.small,
            }}
            ListFooterComponent={historyStart()}
            renderItem={({ item, index }) => {
              // A minute ends on the newer side of the row. Prepending history
              // can then never remove a time label from the current anchor.
              const next = newestFirst[index - 1];
              const showTime =
                !next ||
                Math.floor(next.created_at_ms / 60_000) !== Math.floor(item.created_at_ms / 60_000);
              return (
                <View>
                  <MessageBody
                    eventId={item.event_id}
                    parts={item.parts}
                    connected={connected}
                    inViewport={visible && visibleKeys.has(item.event_id)}
                    generation={generation}
                    user={item.role === 'user'}
                    interrupted={item.interrupted}
                    quote={quote(item.reply_to)}
                  />
                  {showTime && (
                    <Text
                      tone="secondary"
                      variant="caption"
                      style={{ alignSelf: 'center', marginVertical: space.small }}
                    >
                      {clock.group(item.created_at_ms)}
                    </Text>
                  )}
                </View>
              );
            }}
          />
        </AnswerDestination>
        <EdgeFade edge="top" height={space.small} />
        <EdgeFade edge="bottom" height={space.medium} />
        {!jumpInHeader && jump}
      </View>
    </Page>
  );
}
