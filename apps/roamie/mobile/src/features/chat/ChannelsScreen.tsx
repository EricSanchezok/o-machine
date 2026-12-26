// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import RefreshCw from 'lucide-react-native/icons/refresh-cw';
import { useCallback, useState } from 'react';
import { FlatList, Keyboard, View } from 'react-native';
import { channelRows } from '../../bridge/channels';
import { request } from '../../bridge/client';
import { failureTitle } from '../../bridge/failure';
import { useResource } from '../../bridge/operations';
import { ConversationIcon } from '../../design/glyphs';
import { Action, Row } from '../../design/primitives/Action';
import { Field } from '../../design/primitives/Field';
import { EmptyState, Page } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { formatMoment } from '../../i18n/locale';

type Props = {
  generation: string;
  back: () => void;
  open: (sourceId: string, title: string) => void;
};

export function ChannelsScreen({ generation, back, open }: Props) {
  const { t, language } = useLanguage();
  const directory = useResource(useCallback(() => request(generation, 'channels'), [generation]));
  const [search, setSearch] = useState('');
  const matches = channelRows(directory.value ?? [], t('channel'), search);
  return (
    <Page
      title={t('channels')}
      back={back}
      scroll={false}
      action={
        <Action
          iconOnly
          icon={RefreshCw}
          label={t('refresh')}
          busy={directory.loading}
          onPress={directory.refresh}
        />
      }
    >
      <FlatList
        data={matches}
        keyboardShouldPersistTaps="handled"
        keyboardDismissMode="on-drag"
        keyExtractor={(channel) => channel.source_id}
        contentContainerStyle={{ padding: space.regular, gap: space.small }}
        ListHeaderComponent={
          directory.value?.length === 0 && !search ? null : (
            <Field
              label={t('search')}
              value={search}
              onChangeText={setSearch}
              autoCorrect={false}
              autoCapitalize="none"
              returnKeyType="search"
            />
          )
        }
        renderItem={({ item }) => {
          const lastEvent = item.last_event_at_ms;
          const status = t(item.online ? 'connected' : 'offline');
          return (
            <Row
              testID="channel-entry"
              title={item.title}
              titleLines={2}
              detail={
                lastEvent === null
                  ? status
                  : [status, formatMoment(lastEvent, language)].join(' · ')
              }
              icon={ConversationIcon}
              disclosure
              onPress={() => {
                Keyboard.dismiss();
                open(item.source_id, item.title);
              }}
            />
          );
        }}
        ListEmptyComponent={
          directory.error ? (
            <View style={{ gap: space.small }}>
              <Text tone="danger">{t(failureTitle(directory.error))}</Text>
              <Action label={t('retry')} onPress={directory.refresh} />
            </View>
          ) : (
            <EmptyState
              title={t(
                directory.loading ? 'loading' : search.trim() ? 'noMatchingChannels' : 'noChannels',
              )}
            />
          )
        }
      />
    </Page>
  );
}
