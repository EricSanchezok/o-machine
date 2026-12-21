// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ArrowDown from 'lucide-react-native/icons/arrow-down';
import RefreshCw from 'lucide-react-native/icons/refresh-cw';
import { useCallback, useMemo, useState } from 'react';
import { FlatList, View } from 'react-native';
import { request } from '../../bridge/client';
import { failureTitle } from '../../bridge/failure';
import { useResource } from '../../bridge/operations';
import type { Message } from '../../bridge/types';
import { Action } from '../../design/primitives/Action';
import { Page } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { formatMoment } from '../../i18n/locale';
import { MessageBody } from './messages/MessageBody';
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
  const { list, newestFirst, events, following, pause, goToLatest } = useConversationList(messages);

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
    // Keep the paging action in place until the next rows are ready. A shorter
    // loading label would clamp the viewport and shift the oldest visible row.
    const before = page.value?.next_before;
    if (!before && !page.loading) {
      if (history.before === null) return null;
      return (
        <View style={{ minHeight: size.action, justifyContent: 'center' }}>
          <Text tone="secondary" variant="detail" style={{ textAlign: 'center' }}>
            {t('channelStart')}
          </Text>
        </View>
      );
    }
    return (
      <Action
        label={t('earlier')}
        busy={page.loading}
        onPress={() => {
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
        <Action
          iconOnly
          icon={RefreshCw}
          label={t('refresh')}
          busy={page.loading}
          onPress={refresh}
        />
      }
    >
      <Text
        tone="secondary"
        variant="caption"
        style={{ textAlign: 'center', paddingHorizontal: space.regular }}
      >
        {t('readOnly')}
      </Text>
      <FlatList
        ref={list}
        inverted
        data={newestFirst}
        keyExtractor={(message) => message.event_id}
        {...events}
        contentContainerStyle={{
          paddingHorizontal: space.large,
          paddingVertical: space.regular,
          flexGrow: 1,
          justifyContent: 'flex-end',
          gap: space.medium,
        }}
        ListFooterComponent={historyStart()}
        renderItem={({ item }) => (
          <View style={{ gap: space.tiny }}>
            <MessageBody
              parts={item.parts}
              generation={generation}
              user={item.role === 'user'}
              interrupted={item.interrupted}
              quote={quote(item.reply_to)}
            />
            <Text
              variant="caption"
              tone="secondary"
              style={{ textAlign: item.role === 'user' ? 'right' : 'left' }}
            >
              {formatMoment(item.created_at_ms, language)}
            </Text>
          </View>
        )}
      />
      {!following && (
        <Action icon={ArrowDown} label={t('latest')} onPress={() => goToLatest(!reduceMotion)} />
      )}
    </Page>
  );
}
