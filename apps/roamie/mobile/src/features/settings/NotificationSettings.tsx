// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import RefreshCw from 'lucide-react-native/icons/refresh-cw';
import { botDisplayNames } from '../../bridge/botDirectory';
import {
  type NotificationPreferences,
  notificationOptions,
  toggleBot,
} from '../../bridge/notifications';
import { useCommand } from '../../bridge/operations';
import type { ActiveHome } from '../../bridge/types';
import { useNotifications } from '../../bridge/useNotifications';
import { Action } from '../../design/primitives/Action';
import { Group, Page } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { ToggleRow } from '../../design/primitives/ToggleRow';
import { useLanguage } from '../../i18n/Language';
import { NotificationRegistration } from './NotificationRegistration';
import { QuietHoursEditor } from './QuietHoursEditor';

export function NotificationSettings({ home, back }: { home: ActiveHome; back: () => void }) {
  const { t } = useLanguage();
  const { generation } = home.session;
  const { directory, loading, error, refresh, save } = useNotifications(generation);
  const { run, busy } = useCommand();
  const options = directory && notificationOptions(directory);
  const preferences = directory?.device.preferences;
  const disabled = loading || busy || directory?.offline;
  const bots = botDisplayNames(home.bots, {
    references: { ids: preferences?.followed_bots ?? [], label: t('unlistedBot') },
  });
  function update(changes: Partial<NotificationPreferences>) {
    return run(async () => {
      if (preferences) await save({ ...preferences, ...changes });
    });
  }
  return (
    <Page
      title={t('notifications')}
      back={back}
      action={
        <Action icon={RefreshCw} iconOnly busy={loading} label={t('refresh')} onPress={refresh} />
      }
    >
      <Text variant="heading">{home.machine.label}</Text>
      {!home.machine.control ? (
        <Text tone="secondary">{t('noControl')}</Text>
      ) : error ? (
        <Action label={t('retry')} onPress={refresh} />
      ) : (
        directory &&
        options &&
        preferences && (
          <>
            {options.registered && (
              <>
                <Group>
                  <ToggleRow
                    title={t('notificationReplies')}
                    detail={t('notificationRepliesDetail')}
                    checked={preferences.replies}
                    disabled={disabled}
                    change={(replies) => void update({ replies })}
                  />
                </Group>
                <QuietHoursEditor
                  schedule={preferences.quiet_hours}
                  disabled={!!disabled}
                  change={(quiet_hours) => update({ quiet_hours })}
                />
                <Group title={t('notificationFollow')}>
                  {[...bots].map(([id, name]) => {
                    const checked = preferences.followed_bots.includes(id);
                    return (
                      <ToggleRow
                        key={id}
                        title={name}
                        checked={checked}
                        disabled={disabled || (!checked && preferences.followed_bots.length >= 64)}
                        change={() =>
                          void update({ followed_bots: toggleBot(preferences.followed_bots, id) })
                        }
                      />
                    );
                  })}
                </Group>
                <Text variant="detail" tone="secondary">
                  {t(
                    preferences.followed_bots.length >= 64
                      ? 'notificationFollowLimit'
                      : 'notificationFollowDetail',
                  )}
                </Text>
              </>
            )}
            <NotificationRegistration
              directory={directory}
              options={options}
              generation={generation}
              machine={home.machine.label}
              refresh={refresh}
              loading={loading || busy}
            />
          </>
        )
      )}
    </Page>
  );
}
