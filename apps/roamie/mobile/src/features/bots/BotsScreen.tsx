// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { Archive, ChevronRight, Plus, RefreshCw } from 'lucide-react-native';
import { useCallback, useEffect, useState } from 'react';
import { useWindowDimensions, View } from 'react-native';
import { request } from '../../bridge/client';
import { failureTitle } from '../../bridge/failure';
import { useCommand, useResource } from '../../bridge/operations';
import type { Bot, BotCursor } from '../../bridge/types';
import { Action, Row } from '../../design/primitives/Action';
import { Field } from '../../design/primitives/Field';
import { Group, Page, Sheet } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { formatMoment } from '../../i18n/locale';

export function BotsScreen({
  generation,
  back,
  open,
}: {
  generation: string;
  back: () => void;
  open: (bot: Bot) => void;
}) {
  const { t, language } = useLanguage();
  const { colors } = useTheme();
  const { width, fontScale } = useWindowDimensions();
  const [creating, create] = useState(false);
  const [name, setName] = useState('');
  const [role, setRole] = useState('');
  const [search, setSearch] = useState('');
  const [query, setQuery] = useState('');
  const [closed, setClosed] = useState(false);
  type DirectoryPage = { items: Bot[]; cursor: BotCursor | null };
  const [pages, setPages] = useState<DirectoryPage & { first: DirectoryPage }>();
  const { busy, run } = useCommand();
  useEffect(() => {
    const timer = setTimeout(() => {
      setQuery(search.trim());
      setPages(undefined);
    }, 300);
    return () => clearTimeout(timer);
  }, [search]);

  const directory = useResource(
    useCallback(
      () =>
        request(generation, 'bots', {
          closed,
          cursor: null,
          search: query || null,
        }),
      [generation, query, closed],
    ),
  );
  const first = directory.value;
  const more = pages?.first === first ? pages : undefined;
  const cursor = more ? more.cursor : directory.value?.cursor;
  const bots = (directory.value?.items ?? []).concat(more?.items ?? []);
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
          onPress={() => create(true)}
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
          onPress={() => {
            setPages(undefined);
            setClosed(!closed);
          }}
        />
        <Action
          label={t('refresh')}
          iconOnly={width / fontScale < 440}
          icon={RefreshCw}
          onPress={() => {
            setPages(undefined);
            directory.refresh();
          }}
          busy={directory.loading}
        />
      </View>
      {directory.error ? (
        <Text tone="danger">{t(failureTitle(directory.error))}</Text>
      ) : (
        <Group>
          {!directory.loading && !bots.length && (
            <Text tone="secondary" style={{ padding: space.regular }}>
              {t('noBots')}
            </Text>
          )}
          {bots.map((bot) => (
            <Row
              key={bot.bot_id}
              title={bot.name}
              titleLines={2}
              detailLines={2}
              onPress={() => open(bot)}
              detail={[t(bot.status), formatMoment(bot.updated_at_ms, language), bot.status_note]
                .filter(Boolean)
                .join(' · ')}
              trailing={<ChevronRight size={size.smallIcon} color={colors.secondary} />}
            />
          ))}
        </Group>
      )}
      {first && cursor && (
        <Action
          label={t('more')}
          busy={busy}
          onPress={() =>
            run(async () => {
              const page = await request(generation, 'bots', {
                closed,
                cursor,
                search: query || null,
              });
              setPages({
                first,
                items: (more?.items ?? []).concat(page.items),
                cursor: page.cursor,
              });
            })
          }
        />
      )}
      {creating && (
        <Sheet title={t('newBot')} dismiss={() => create(false)}>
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
                create(false);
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
