// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ChevronDown from 'lucide-react-native/icons/chevron-down';
import ChevronUp from 'lucide-react-native/icons/chevron-up';
import HardDrive from 'lucide-react-native/icons/hard-drive';
import RefreshCw from 'lucide-react-native/icons/refresh-cw';
import Share2 from 'lucide-react-native/icons/share-2';
import { useCallback, useState } from 'react';
import { native, request } from '../../bridge/client';
import { failureTitle } from '../../bridge/failure';
import { useCommand, useResource } from '../../bridge/operations';
import type { ActiveHome } from '../../bridge/types';
import { Action, Row } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { Group, Page } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { useLanguage } from '../../i18n/Language';
import { formatBytes } from '../../i18n/locale';
import { connectionSummary } from './connection';
import { StagedAttachment } from './messages/StagedAttachment';
import { outboxRows } from './timeline/outbox';

export function ConnectionStorageScreen({ home, back }: { home: ActiveHome; back: () => void }) {
  const { t, language } = useLanguage();
  const showDialog = useDialog();
  const { run, busy } = useCommand();
  const { generation, environment, pending } = home.session;
  const control = environment.planes.control;
  const { transfers } = outboxRows(pending, home.uploads);
  const cache = useResource(useCallback(() => native.mediaCacheBytes(home.active), [home.active]));
  const [expanded, setExpanded] = useState(false);
  const usage = useResource(
    useCallback(
      async () => (expanded && control ? request(generation, 'context') : null),
      [generation, control, expanded],
    ),
  );
  const percent = usage.value?.usage_percent;
  function clear() {
    showDialog(t('cache'), t('clearConfirm'), [
      { text: t('cancel'), style: 'cancel' },
      {
        text: t('clearCache'),
        style: 'destructive',
        onPress: () =>
          void run(async () => {
            await native.clearMediaCache(home.active);
            cache.refresh();
            showDialog(t('cacheCleared'));
          }),
      },
    ]);
  }
  return (
    <Page
      title={t('diagnostics')}
      back={back}
      action={
        <Action
          iconOnly
          label={t('refresh')}
          icon={RefreshCw}
          busy={cache.loading || usage.loading}
          onPress={() => {
            cache.refresh();
            if (expanded && control) usage.refresh();
          }}
        />
      }
    >
      <Group>
        <Row title={home.machine.label} detail={t(connectionSummary(home.session))} />
        {!control && <Row title={t('limited')} detail={t('conversationOnlyNote')} />}
        <Row
          title={t('technicalDetails')}
          icon={expanded ? ChevronUp : ChevronDown}
          accessibilityState={{ expanded }}
          onPress={() => setExpanded((value) => !value)}
        />
        {expanded && (
          <>
            <Row title={t('dataChannel')} detail={t(environment.data)} />
            {control && <Row title={t('signals')} detail={t(environment.signal)} />}
            <Row title={t('outbox')} detail={t('pendingCount', { count: pending.length })} />
            {control && (
              <Row
                title={t('context')}
                detail={
                  percent != null
                    ? new Intl.NumberFormat(language, {
                        style: 'percent',
                        maximumFractionDigits: 1,
                      }).format(percent / 100)
                    : t(usage.loading ? 'loading' : 'unavailable')
                }
              />
            )}
          </>
        )}
        {!!home.failure && <Text tone="danger">{t(failureTitle(home.failure))}</Text>}
      </Group>
      {transfers.length > 0 && (
        <Group title={t('uploads')}>
          {transfers.map(({ file, upload }) => (
            <StagedAttachment
              key={`${upload.message}/${upload.attachment}`}
              generation={generation}
              file={file}
              upload={upload}
            />
          ))}
        </Group>
      )}
      <Group title={t('device')}>
        <Row
          icon={HardDrive}
          title={t('clearCache')}
          detail={
            cache.value === undefined
              ? t(cache.loading ? 'loading' : 'unavailable')
              : t('cacheUsage', { size: formatBytes(cache.value, language) })
          }
          onPress={clear}
          disabled={busy || cache.loading || cache.value === 0}
        />
        <Row
          icon={Share2}
          title={t('exportInfo')}
          detail={t('safeReport')}
          disabled={busy}
          onPress={() => void run(() => native.shareDiagnostics(generation))}
        />
      </Group>
    </Page>
  );
}
