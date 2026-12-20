// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useCallback, useState } from 'react';
import { service } from '../../bridge/client';
import { useCommand, useResource } from '../../bridge/operations';
import type { BodySession, DevicePhase } from '../../bridge/services';
import { Row } from '../../design/primitives/Action';
import { Group, Sheet } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { useLanguage } from '../../i18n/Language';
import { formatMoment, type MessageKey } from '../../i18n/locale';
import { ServicePage, type ServiceProps } from './ServicePage';

const labels = {
  detached: 'deviceDetached',
  safety_locked: 'deviceSafetyLocked',
  ready_idle: 'deviceReady',
  cerebellum_active: 'deviceRunning',
  brain_tool_active: 'deviceTool',
  emergency_hold: 'deviceEmergency',
  paused_by_human: 'deviceManual',
} as const satisfies Record<DevicePhase, MessageKey>;

export function DevicesScreen({ generation, target, back }: ServiceProps) {
  const { t, language } = useLanguage();
  const { namespace } = target;
  const { run, busy } = useCommand();
  const [device, inspect] = useState<BodySession>();
  const source = useResource(
    useCallback(() => service(generation, namespace, 'list_devices'), [generation, namespace]),
  );
  function summary(item: BodySession) {
    return [t(item.online ? 'deviceOnline' : 'offline'), t(labels[item.state])].join(' · ');
  }
  return (
    <ServicePage
      title={t('embodied')}
      back={back}
      instance={namespace}
      source={source}
      empty={!source.value?.length}
    >
      <Group>
        {source.value?.map((item) => (
          <Row
            key={item.body_id}
            title={item.display_name}
            detail={summary(item)}
            disabled={busy}
            onPress={
              target.actions.includes('session.inspect')
                ? () =>
                    run(async () =>
                      inspect(
                        await service(generation, namespace, 'inspect_device', {
                          body_id: item.body_id,
                        }),
                      ),
                    )
                : undefined
            }
          />
        ))}
      </Group>
      {device && (
        <Sheet title={t('deviceSession')} dismiss={() => inspect(undefined)}>
          <Text variant="title">{device.display_name}</Text>
          <Text variant="detail" tone="secondary">
            {[device.kind_label, device.body_id].filter(Boolean).join(' · ')}
          </Text>
          <Text>{summary(device)}</Text>
          {device.safety_locked && device.state !== 'safety_locked' && (
            <Text tone="danger">{t('deviceSafetyLocked')}</Text>
          )}
          {device.bound_bot_id && <Text>{t('deviceBot', { bot: device.bound_bot_id })}</Text>}
          <Text>{t('deviceSteps', { count: device.total_steps })}</Text>
          {!!device.last_perception_at_ms && (
            <Text variant="detail">
              {t('deviceLastSeen', { time: formatMoment(device.last_perception_at_ms, language) })}
            </Text>
          )}
        </Sheet>
      )}
    </ServicePage>
  );
}
