// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useCallback } from 'react';
import { service } from '../../bridge/client';
import { useCommand, useResource } from '../../bridge/operations';
import type { BodySession, DevicePhase } from '../../bridge/services';
import { Row } from '../../design/primitives/Action';
import { Group } from '../../design/primitives/Page';
import { Sheet } from '../../design/primitives/Sheet';
import { Text } from '../../design/primitives/Text';
import { useLanguage } from '../../i18n/Language';
import { formatMoment, type MessageKey } from '../../i18n/locale';
import { ServicePage, type ServiceProps, useServiceDetail } from './ServicePage';

const labels = {
  detached: 'deviceDetached',
  safety_locked: 'deviceSafetyLocked',
  ready_idle: 'deviceReady',
  cerebellum_active: 'deviceRunning',
  brain_tool_active: 'deviceTool',
  emergency_hold: 'deviceEmergency',
  paused_by_human: 'deviceManual',
} as const satisfies Record<DevicePhase, MessageKey>;

export function DevicesScreen({
  generation,
  target,
  back,
  botNames,
}: ServiceProps & { botNames: ReadonlyMap<string, string> }) {
  const { t, language } = useLanguage();
  const { namespace } = target;
  const { run, busy } = useCommand();
  const source = useResource(
    useCallback(() => service(generation, namespace, 'list_devices'), [generation, namespace]),
  );
  const [selectedSession, setSelectedSession] = useServiceDetail<BodySession>(source);
  function summary(item: BodySession) {
    return [t(item.online ? 'deviceOnline' : 'offline'), t(labels[item.state])].join(' · ');
  }
  return (
    <ServicePage
      title={t('embodied')}
      back={back}
      target={target}
      source={source}
      emptyMessage={!source.value?.length ? t('noDevices') : undefined}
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
                      setSelectedSession(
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
      {selectedSession && (
        <Sheet title={t('deviceSession')} dismiss={() => setSelectedSession(undefined)}>
          <Text variant="title">{selectedSession.display_name}</Text>
          <Text variant="detail" tone="secondary">
            {[selectedSession.kind_label, selectedSession.body_id].filter(Boolean).join(' · ')}
          </Text>
          <Text>{summary(selectedSession)}</Text>
          {selectedSession.safety_locked && selectedSession.state !== 'safety_locked' && (
            <Text tone="danger">{t('deviceSafetyLocked')}</Text>
          )}
          {selectedSession.bound_bot_id && (
            <Text>
              {t('deviceBot', {
                bot: botNames.get(selectedSession.bound_bot_id) ?? selectedSession.bound_bot_id,
              })}
            </Text>
          )}
          <Text>{t('deviceSteps', { count: selectedSession.total_steps })}</Text>
          {!!selectedSession.last_perception_at_ms && (
            <Text variant="detail">
              {t('deviceLastSeen', {
                time: formatMoment(selectedSession.last_perception_at_ms, language),
              })}
            </Text>
          )}
        </Sheet>
      )}
    </ServicePage>
  );
}
