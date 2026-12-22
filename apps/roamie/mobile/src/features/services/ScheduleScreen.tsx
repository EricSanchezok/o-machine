// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Pause from 'lucide-react-native/icons/pause';
import Play from 'lucide-react-native/icons/play';
import { useCallback } from 'react';
import { View } from 'react-native';
import { service } from '../../bridge/client';
import { useCommand, useResource } from '../../bridge/operations';
import type { ScheduledJob } from '../../bridge/services';
import { Action } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { Group } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { formatMoment } from '../../i18n/locale';
import { PageControls, ServicePage, type ServiceProps, usePageCursor } from './ServicePage';

const statusLabels = {
  active: 'listActive',
  paused: 'listPaused',
  completed: 'listCompleted',
  cancelled: 'jobCancelled',
} as const;

export function ScheduleScreen({ generation, target, back, machineName }: ServiceProps) {
  const { t, language } = useLanguage();
  const { run, busy } = useCommand();
  const showDialog = useDialog();
  const { namespace, actions } = target;
  const page = usePageCursor();
  const source = useResource(
    useCallback(
      () => service(generation, namespace, 'list_jobs', { cursor: page.cursor }),
      [generation, namespace, page.cursor],
    ),
  );
  const editable = actions.includes('job.update') && actions.includes('job.get');
  function confirm(job: ScheduledJob) {
    const paused = job.status === 'active';
    const action = t(paused ? 'pauseJob' : 'resumeJob');
    showDialog(action, t('confirmJob', { name: machineName, title: job.title, action }), [
      { text: t('cancel'), style: 'cancel' },
      {
        text: t('confirm'),
        onPress: () =>
          run(async () => {
            try {
              await service(generation, namespace, 'set_job_paused', {
                job_id: job.id,
                updated_at_ms: job.updated_at_ms,
                paused,
              });
            } finally {
              source.refresh();
            }
          }),
      },
    ]);
  }
  return (
    <ServicePage
      title={t('scheduler')}
      target={target}
      source={source}
      back={back}
      emptyMessage={!source.value?.jobs.length && !page.cursor ? t('noJobs') : undefined}
    >
      {source.value?.jobs.map((job) => (
        <Group key={job.id}>
          <View style={{ gap: space.small, padding: space.regular }}>
            <Text variant="action">{job.title}</Text>
            <Text tone="secondary" variant="detail">
              {t(statusLabels[job.status])}
            </Text>
            {!!job.next_fire_at_ms && (
              <Text variant="detail">
                {t('scheduledAt', { time: formatMoment(job.next_fire_at_ms, language) })}
              </Text>
            )}
            {!!job.last_fired_at_ms && (
              <Text variant="detail">
                {t('firedAt', { time: formatMoment(job.last_fired_at_ms, language) })}
              </Text>
            )}
            {job.managed ? (
              <Text tone="secondary" variant="detail">
                {t('managedJob')}
              </Text>
            ) : (
              editable &&
              (job.status === 'active' || job.status === 'paused') && (
                <Action
                  tone="surface"
                  label={t(job.status === 'paused' ? 'resumeJob' : 'pauseJob')}
                  icon={job.status === 'paused' ? Play : Pause}
                  disabled={busy}
                  onPress={() => confirm(job)}
                />
              )
            )}
          </View>
        </Group>
      ))}
      <PageControls page={page} next={source.value?.next_cursor ?? null} />
    </ServicePage>
  );
}
