// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import RefreshCw from 'lucide-react-native/icons/refresh-cw';
import { useCallback, useMemo, useState } from 'react';
import { FlatList, View } from 'react-native';
import { request } from '../../bridge/client';
import { failureTitle } from '../../bridge/failure';
import { useResource } from '../../bridge/operations';
import type { Message } from '../../bridge/types';
import { Action } from '../../design/primitives/Action';
import { EdgeFade } from '../../design/primitives/EdgeFade';
import { Page } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { conversationClock } from '../../i18n/locale';
import { HistoryBoundary } from './messages/HistoryBoundary';
import { JumpToLatest } from './messages/JumpToLatest';
import { MessageBody } from './messages/MessageBody';
import { visibleAnswer } from './timeline/messageParts';
import { quoteLookup } from './timeline/messageText';
import { useConversationList } from './timeline/useConversationList';

type Props = {
  generation: string;
  sourceId: string;
  back: () => void;
};

type LoadedHistory = { before: string | null; messages: Message[] };
const empty: LoadedHistory = { before: null, messages: [] };

export function ChannelHistoryScreen({ generation, sourceId, back }: Props) {
  const { t, language } = useLanguage();
  const { reduceMotion } = useTheme();
  const [history, setHistory] = useState(empty);
  const page = useResource(
    useCallback(
      () => request(generation, 'channel_history', { source_id: sourceId, before: history.before }),
      [generation, sourceId, history.before],
    ),
  );
  const messages = useMemo(
    () => (page.value ? page.value.messages.concat(history.messages) : history.messages),
    [page.value, history.messages],
  );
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
    if (history.before === null) page.refresh();
    else setHistory(empty);
  }

  function historyStart() {
    if (page.error) {
      return (
        <View style={{ gap: space.small }}>
          <Text tone="danger">{t(failureTitle(page.error))}</Text>
          <Action label={t('retry')} onPress={page.refresh} />
        </View>
      );
    }
    if (!messages.length) {
      return <Text tone="secondary">{t(page.loading ? 'loading' : 'empty')}</Text>;
    }
    const before = page.value?.next_before;
    const atStart = !before && !page.loading;
    if (atStart && history.before === null) return null;
    return (
      <HistoryBoundary
        atStart={atStart}
        loading={page.loading}
        loadEarlier={() => {
          if (!before) return;
          pause();
          setHistory({ before, messages });
        }}
      />
    );
  }

  return (
    <Page
      title={sourceId}
      back={back}
      scroll={false}
      action={
        <View style={{ flexDirection: 'row' }}>
          {jumpInHeader && jump}
          <Action
            iconOnly
            icon={RefreshCw}
            label={t('refresh')}
            busy={page.loading}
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
                  inViewport={visibleKeys.has(item.event_id)}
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
        <EdgeFade edge="top" height={space.small} />
        <EdgeFade edge="bottom" height={space.medium} />
        {!jumpInHeader && jump}
      </View>
    </Page>
  );
}
