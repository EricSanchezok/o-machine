// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { botDisplayNames } from '../../bridge/botDirectory';
import type { ActiveHome, Bot } from '../../bridge/types';
import { BotsIcon } from '../../design/glyphs';
import { Action, Row } from '../../design/primitives/Action';
import { EmptyState, Group, Page } from '../../design/primitives/Page';
import { useLanguage } from '../../i18n/Language';
import { formatMoment } from '../../i18n/locale';
import { TurnDetails } from './progress/TurnDetails';
import { quoteLookup } from './timeline/messageText';
import { placeTurns } from './timeline/turns';

export function ActivityScreen({
  home,
  back,
  manage,
  open,
  showMessage,
}: {
  home: ActiveHome;
  back: () => void;
  manage: () => void;
  open: (bot: Bot) => void;
  showMessage: (eventId: string) => void;
}) {
  const { t, language } = useLanguage();
  const names = botDisplayNames(home.bots);
  const turns = placeTurns(home.session);
  const quote = quoteLookup(home.session.messages, t);
  return (
    <Page title={t('activity')} back={back}>
      {turns.length > 0 && (
        <Group title={t('main')}>
          {turns.map((placement) => (
            <TurnDetails
              key={placement.turn.turn_id}
              placement={placement}
              message={quote(placement.anchor ?? null)?.text}
              generation={home.session.generation}
              showMessage={showMessage}
            />
          ))}
        </Group>
      )}
      {home.bots.length > 0 && (
        <Group title={t('bots')}>
          {home.bots.map((bot) => (
            <Row
              key={bot.bot_id}
              disclosure
              icon={BotsIcon}
              title={names.get(bot.bot_id) ?? bot.name}
              titleLines={2}
              detailLines={2}
              detail={[t(bot.status), bot.status_note, formatMoment(bot.updated_at_ms, language)]
                .filter(Boolean)
                .join(' · ')}
              onPress={() => open(bot)}
            />
          ))}
        </Group>
      )}
      {turns.length === 0 && home.bots.length === 0 && <EmptyState title={t('emptyActivity')} />}
      {home.machine.control && <Action label={t('allBots')} tone="surface" onPress={manage} />}
    </Page>
  );
}
