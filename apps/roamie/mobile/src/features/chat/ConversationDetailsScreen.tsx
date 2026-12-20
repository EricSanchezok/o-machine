// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { HardDrive, RefreshCw, Share2 } from 'lucide-react-native';
import { useCallback } from 'react';
import { View } from 'react-native';
import { native, request } from '../../bridge/client';
import { failureTitle } from '../../bridge/failure';
import { useCommand, useResource } from '../../bridge/operations';
import type { ActiveHome } from '../../bridge/types';
import { Action, Row } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { Group, Page } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { formatBytes } from '../../i18n/locale';
import { ProgressChoice } from './ProgressChoice';

export function ConversationDetailsScreen({ home, back }: { home: ActiveHome; back: () => void }) {
  const { t, language } = useLanguage();
  const showDialog = useDialog();
  const { run, busy } = useCommand();
  const { generation, environment, pending } = home.session;
  const control = environment.planes.control;
  const cache = useResource(useCallback(() => native.mediaCacheBytes(home.active), [home.active]));
  const usage = useResource(
    useCallback(
      async () => (control ? request(generation, 'context') : null),
      [generation, control],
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
      title={t('conversationDetails')}
      back={back}
      action={
        <Action
          iconOnly
          label={t('refresh')}
          icon={RefreshCw}
          busy={cache.loading || usage.loading}
          onPress={() => {
            cache.refresh();
            usage.refresh();
          }}
        />
      }
    >
      <Group title={t('main')}>
        <ProgressChoice home={home} bot={null} />
      </Group>
      <Group title={home.machine.display_name}>
        {!control && <Row title={t('limited')} detail={t('conversationOnlyNote')} />}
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
        {!!home.failure && <Text tone="danger">{t(failureTitle(home.failure))}</Text>}
      </Group>
      {home.uploads.length > 0 && (
        <Group title={t('uploads')}>
          {home.uploads.map((upload) => (
            <View key={upload.attachment} style={{ gap: space.small }}>
              <Text>
                {upload.error
                  ? t(failureTitle(upload.error))
                  : new Intl.NumberFormat(language, { style: 'percent' }).format(
                      upload.bytes / Math.max(upload.total, 1),
                    )}
              </Text>
              {!!upload.error && (
                <Action
                  tone="surface"
                  label={t('retryUpload')}
                  disabled={busy}
                  onPress={() =>
                    void run(() =>
                      request(generation, 'retry_upload', {
                        message: upload.message,
                        attachment: upload.attachment,
                      }),
                    )
                  }
                />
              )}
            </View>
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
