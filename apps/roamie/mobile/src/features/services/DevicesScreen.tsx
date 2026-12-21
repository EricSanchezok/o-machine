// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Check from 'lucide-react-native/icons/check';
import Copy from 'lucide-react-native/icons/copy';
import { useCallback } from 'react';
import { botDisplayNames } from '../../bridge/botDirectory';
import { service } from '../../bridge/client';
import { directoryLabels } from '../../bridge/directoryLabels';
import { useCommand, useCopyText, useResource } from '../../bridge/operations';
import type { BodySession, DevicePhase } from '../../bridge/services';
import type { Bot } from '../../bridge/types';
import { Action, Row } from '../../design/primitives/Action';
import { Group } from '../../design/primitives/Page';
import { Sheet } from '../../design/primitives/Sheet';
import { Text } from '../../design/primitives/Text';
import { useLanguage } from '../../i18n/Language';
import { formatMoment, type MessageKey } from '../../i18n/locale';
import { ServicePage, type ServiceProps } from './ServicePage';
import { useServiceDetail } from './useServiceDetail';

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
  bots,
}: ServiceProps & { bots: readonly Bot[] }) {
  const { t } = useLanguage();
  const { namespace } = target;
  const canInspect = target.actions.includes('session.inspect');
  const { run, busy } = useCommand();
  const source = useResource(
    useCallback(() => service(generation, namespace, 'list_devices'), [generation, namespace]),
  );
  const [selectedSession, setSelectedSession] = useServiceDetail<BodySession>(source);
  const names = new Map(source.value?.map((session) => [session.body_id, session.display_name]));
  if (selectedSession) names.set(selectedSession.body_id, selectedSession.display_name);
  const deviceNames = directoryLabels(names, { fallback: t('unnamedDevice') });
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
            title={deviceNames.get(item.body_id) ?? item.display_name}
            detail={summary(item)}
            disabled={busy}
            disclosure={canInspect}
            onPress={
              canInspect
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
        <DeviceDetails
          key={selectedSession.body_id}
          session={selectedSession}
          name={deviceNames.get(selectedSession.body_id) ?? selectedSession.display_name}
          summary={summary(selectedSession)}
          bots={bots}
          dismiss={() => setSelectedSession(undefined)}
        />
      )}
    </ServicePage>
  );
}

function DeviceDetails({
  session,
  name,
  summary,
  bots,
  dismiss,
}: {
  session: BodySession;
  name: string;
  summary: string;
  bots: readonly Bot[];
  dismiss: () => void;
}) {
  const { t, language } = useLanguage();
  const { copied, copy } = useCopyText(session.body_id);
  const controller = session.bound_bot_id;
  const botName =
    controller &&
    botDisplayNames(bots, {
      references: { ids: [controller], label: t('unlistedBot') },
    }).get(controller);
  return (
    <Sheet title={t('deviceSession')} dismiss={dismiss}>
      <Text variant="title">{name}</Text>
      <Text tone="secondary" variant="detail">
        {[session.kind_label, summary].filter(Boolean).join(' · ')}
      </Text>
      {session.safety_locked && session.state !== 'safety_locked' && (
        <Text tone="danger">{t('deviceSafetyLocked')}</Text>
      )}
      {!!botName && <Text>{t('deviceBot', { bot: botName })}</Text>}
      <Text>{t('deviceSteps', { count: session.total_steps })}</Text>
      {!!session.last_perception_at_ms && (
        <Text variant="detail" tone="secondary">
          {t('deviceLastSeen', { time: formatMoment(session.last_perception_at_ms, language) })}
        </Text>
      )}
      <Action
        label={t(copied ? 'copied' : 'copyDeviceId')}
        icon={copied ? Check : Copy}
        tone="surface"
        onPress={copy}
        accessibilityLiveRegion="polite"
      />
    </Sheet>
  );
}
