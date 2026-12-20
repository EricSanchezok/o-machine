// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { Activity, Bot as BotIcon } from 'lucide-react-native';
import type { ActiveHome, Bot } from '../../bridge/types';
import { Action, Row } from '../../design/primitives/Action';
import { Group, Page } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { useLanguage } from '../../i18n/Language';
import { formatMoment } from '../../i18n/locale';

export function ActivityScreen({
  home,
  back,
  manage,
  open,
  conversation,
}: {
  home: ActiveHome;
  back: () => void;
  manage: () => void;
  open: (bot: Bot) => void;
  conversation: () => void;
}) {
  const { t, language } = useLanguage();
  const turns = home.session.turns;
  return (
    <Page title={t('activity')} back={back}>
      {turns.length > 0 && (
        <Group title={t('main')}>
          {turns.map((turn) => (
            <Row
              key={turn.turn_id}
              icon={Activity}
              title={t('taskProgress')}
              detail={t('stepCount', { count: turn.steps.length })}
              onPress={conversation}
            />
          ))}
        </Group>
      )}
      {home.bots.length > 0 && (
        <Group title={t('bots')}>
          {home.bots.map((bot) => (
            <Row
              key={bot.bot_id}
              icon={BotIcon}
              title={bot.name}
              detail={[t(bot.status), formatMoment(bot.updated_at_ms, language)].join(' · ')}
              onPress={() => open(bot)}
            />
          ))}
        </Group>
      )}
      {turns.length === 0 && home.bots.length === 0 && (
        <Text tone="secondary">{t('emptyActivity')}</Text>
      )}
      {home.machine.control && <Action label={t('allBots')} tone="surface" onPress={manage} />}
    </Page>
  );
}
