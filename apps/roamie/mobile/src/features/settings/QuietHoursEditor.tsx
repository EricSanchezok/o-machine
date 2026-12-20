// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Minus from 'lucide-react-native/icons/minus';
import Plus from 'lucide-react-native/icons/plus';
import { useState } from 'react';
import { View } from 'react-native';
import { adjustTime, clockTime, type QuietHours } from '../../bridge/notifications';
import { Action, Row } from '../../design/primitives/Action';
import { Group, Sheet } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { ToggleRow } from '../../design/primitives/ToggleRow';
import { space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';

type Boundary = 'start_minute' | 'end_minute';

export function QuietHoursEditor({
  schedule,
  disabled,
  change,
}: {
  schedule: QuietHours | null;
  disabled: boolean;
  change: (next: QuietHours | null) => Promise<void>;
}) {
  const { t } = useLanguage();
  const [editing, edit] = useState<{ boundary: Boundary; value: number }>();
  const zone = Intl.DateTimeFormat().resolvedOptions().timeZone || 'UTC';
  const conflict =
    editing &&
    schedule &&
    editing.value === schedule[editing.boundary === 'start_minute' ? 'end_minute' : 'start_minute'];
  return (
    <>
      <Group>
        <ToggleRow
          title={t('quietHours')}
          detail={schedule ? t('quietZone', { zone: schedule.time_zone }) : t('quietInfo')}
          disabled={disabled}
          checked={!!schedule}
          change={(enabled) =>
            void change(
              enabled ? { time_zone: zone, start_minute: 22 * 60, end_minute: 8 * 60 } : null,
            )
          }
        />
        {schedule && (
          <>
            <Row
              title={t('quietStart')}
              disabled={disabled}
              trailing={<Text>{clockTime(schedule.start_minute)}</Text>}
              onPress={() => edit({ boundary: 'start_minute', value: schedule.start_minute })}
            />
            <Row
              title={t('quietEnd')}
              disabled={disabled}
              trailing={<Text>{clockTime(schedule.end_minute)}</Text>}
              onPress={() => edit({ boundary: 'end_minute', value: schedule.end_minute })}
            />
            {zone !== schedule.time_zone && (
              <Row
                title={t('quietLocal', { zone })}
                disabled={disabled}
                onPress={() => void change({ ...schedule, time_zone: zone })}
              />
            )}
          </>
        )}
      </Group>
      {editing && schedule && (
        <Sheet
          title={t(editing.boundary === 'start_minute' ? 'quietStart' : 'quietEnd')}
          dismiss={() => edit(undefined)}
        >
          <View
            style={{
              flexDirection: 'row',
              justifyContent: 'center',
              gap: space.section,
              paddingBottom: space.medium,
            }}
          >
            {(['hour', 'minute'] as const).map((unit, index) => {
              const adjust = (direction: 1 | -1) =>
                edit({ ...editing, value: adjustTime(editing.value, unit, direction) });
              return (
                <View key={unit} style={{ alignItems: 'center', gap: space.medium }}>
                  <Action
                    tone="surface"
                    iconOnly
                    icon={Plus}
                    label={t(unit === 'hour' ? 'quietHourUp' : 'quietMinuteUp')}
                    onPress={() => adjust(1)}
                  />
                  <Text variant="display">{clockTime(editing.value).split(':')[index]}</Text>
                  <Action
                    tone="surface"
                    iconOnly
                    icon={Minus}
                    label={t(unit === 'hour' ? 'quietHourDown' : 'quietMinuteDown')}
                    onPress={() => adjust(-1)}
                  />
                </View>
              );
            })}
          </View>
          {conflict && <Text tone="danger">{t('quietDifferent')}</Text>}
          <Action
            tone="primary"
            disabled={!!conflict || disabled}
            label={t('save')}
            onPress={() => {
              const next = { ...schedule, [editing.boundary]: editing.value };
              edit(undefined);
              void change(next);
            }}
          />
        </Sheet>
      )}
    </>
  );
}
