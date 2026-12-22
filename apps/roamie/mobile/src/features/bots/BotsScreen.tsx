// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Archive from 'lucide-react-native/icons/archive';
import Plus from 'lucide-react-native/icons/plus';
import RefreshCw from 'lucide-react-native/icons/refresh-cw';
import { useContext, useEffect, useState } from 'react';
import { useWindowDimensions, View } from 'react-native';
import { botDisplayNames } from '../../bridge/botDirectory';
import { request } from '../../bridge/client';
import { failureTitle } from '../../bridge/failure';
import { useCommand } from '../../bridge/operations';
import type { ActiveHome, Bot } from '../../bridge/types';
import { useBotDirectory } from '../../bridge/useBotDirectory';
import { BotsIcon } from '../../design/glyphs';
import { Action, Row } from '../../design/primitives/Action';
import { Field } from '../../design/primitives/Field';
import { RouteActive } from '../../design/primitives/Overlay';
import { EmptyState, Group, Page } from '../../design/primitives/Page';
import { Sheet } from '../../design/primitives/Sheet';
import { Text } from '../../design/primitives/Text';
import { size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { formatMoment } from '../../i18n/locale';

export function BotsScreen({
  home,
  back,
  open,
}: {
  home: ActiveHome;
  back: () => void;
  open: (bot: Bot) => void;
}) {
  const { generation } = home.session;
  const { t, language } = useLanguage();
  const { width, fontScale } = useWindowDimensions();
  const [creationOpen, setCreationOpen] = useState(false);
  const routeActive = useContext(RouteActive);
  useEffect(() => {
    if (!routeActive) setCreationOpen(false);
  }, [routeActive]);
  const [name, setName] = useState('');
  const [role, setRole] = useState('');
  const [search, setSearch] = useState('');
  const [query, setQuery] = useState('');
  const [closed, setClosed] = useState(false);
  const { busy, run } = useCommand();
  useEffect(() => {
    const timer = setTimeout(() => {
      setQuery(search.trim());
    }, 300);
    return () => clearTimeout(timer);
  }, [search]);

  const directory = useBotDirectory(home, closed, query);
  const { bots, hasMore, loadingMore, loadMore } = directory;
  const names = botDisplayNames([...home.bots, ...bots]);
  return (
    <Page
      title={t('bots')}
      back={back}
      action={
        <Action
          label={t('newBot')}
          iconOnly
          icon={Plus}
          tone="primary"
          onPress={() => setCreationOpen(true)}
        />
      }
    >
      <Field label={t('search')} value={search} onChangeText={setSearch} returnKeyType="search" />
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: space.small,
        }}
      >
        <Action
          label={t(closed ? 'viewActive' : 'viewClosed')}
          icon={Archive}
          style={{ flexShrink: 1 }}
          onPress={() => setClosed(!closed)}
        />
        <Action
          label={t('refresh')}
          iconOnly={width / fontScale < 440}
          icon={RefreshCw}
          onPress={directory.refresh}
          busy={directory.loading}
        />
      </View>
      {directory.error ? (
        <Text tone="danger">{t(failureTitle(directory.error))}</Text>
      ) : !directory.loading && !hasMore && !bots.length ? (
        <EmptyState
          title={t(query ? 'noMatchingBots' : closed ? 'noClosedBots' : 'noBots')}
          detail={query || closed ? undefined : t('newBotHint')}
        />
      ) : (
        <Group>
          {bots.map((bot) => (
            <Row
              key={bot.bot_id}
              title={names.get(bot.bot_id) ?? bot.name}
              titleLines={2}
              detailLines={2}
              onPress={() => open(bot)}
              detail={[t(bot.status), formatMoment(bot.updated_at_ms, language), bot.status_note]
                .filter(Boolean)
                .join(' · ')}
              icon={BotsIcon}
              disclosure
            />
          ))}
        </Group>
      )}
      {hasMore && (
        <Action
          label={t('more')}
          busy={loadingMore}
          disabled={directory.loading}
          onPress={loadMore}
        />
      )}
      {creationOpen && (
        <Sheet title={t('newBot')} dismiss={() => setCreationOpen(false)}>
          <Field label={t('botName')} value={name} maxLength={80} onChangeText={setName} />
          <Field
            label={t('botRole')}
            value={role}
            multiline
            maxLength={4096}
            onChangeText={setRole}
            style={{ minHeight: size.field * 2, textAlignVertical: 'top' }}
          />
          <Action
            label={t('create')}
            tone="primary"
            busy={busy}
            disabled={!name.trim() || !role.trim()}
            onPress={() =>
              run(async () => {
                const bot = await request(generation, 'create_bot', {
                  name: name.trim(),
                  role: role.trim(),
                });
                setCreationOpen(false);
                setName('');
                setRole('');
                open(bot);
              })
            }
          />
        </Sheet>
      )}
    </Page>
  );
}
