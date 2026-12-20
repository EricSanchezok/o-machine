// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useCallback, useState } from 'react';
import { View } from 'react-native';
import { request } from '../../bridge/client';
import { failureTitle } from '../../bridge/failure';
import { useCommand, useResource } from '../../bridge/operations';
import type { Channel, Message } from '../../bridge/types';
import { Action, Row } from '../../design/primitives/Action';
import { Group, Page } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { formatMoment } from '../../i18n/locale';
import { MessageBody } from './MessageBody';

export function ChannelsScreen({ generation, back }: { generation: string; back: () => void }) {
  const { t, language } = useLanguage();
  const directory = useResource(useCallback(() => request(generation, 'channels'), [generation]));
  const [channel, select] = useState<Channel>();
  const [page, show] = useState<{ messages: Message[]; next_before: string | null }>();
  const { busy, run } = useCommand();
  function load(target: Channel, before: string | null) {
    void run(async () => {
      const response = await request(generation, 'channel_history', {
        source_id: target.source_id,
        before,
      });
      select(target);
      show({
        ...response,
        messages: response.messages.concat(before ? (page?.messages ?? []) : []),
      });
    });
  }
  return (
    <Page
      title={channel?.source_id ?? t('channels')}
      back={channel ? () => select(undefined) : back}
    >
      {channel ? (
        <>
          <Text tone="secondary" variant="detail">
            {t('readOnly')}
          </Text>
          {page?.next_before && (
            <Action
              label={t('earlier')}
              busy={busy}
              onPress={() => load(channel, page.next_before)}
            />
          )}
          {page?.messages.map((message) => (
            <View key={message.event_id} style={{ gap: space.tiny }}>
              <MessageBody
                parts={message.parts}
                generation={generation}
                user={message.role === 'user'}
              />
              <Text variant="caption" tone="secondary">
                {formatMoment(message.created_at_ms, language)}
              </Text>
            </View>
          ))}
        </>
      ) : (
        <Group>
          {directory.error ? (
            <Text tone="danger">{t(failureTitle(directory.error))}</Text>
          ) : directory.value?.length ? (
            directory.value.map((item) => (
              <Row
                key={item.source_id}
                title={item.source_id}
                detail={t(item.online ? 'connected' : 'offline')}
                disabled={busy}
                onPress={() => load(item, null)}
              />
            ))
          ) : (
            <Text tone="secondary">{t(directory.loading ? 'loading' : 'noChannels')}</Text>
          )}
        </Group>
      )}
    </Page>
  );
}
