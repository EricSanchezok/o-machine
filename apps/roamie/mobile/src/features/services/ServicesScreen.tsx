// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { AudioLines, Boxes, RefreshCw } from 'lucide-react-native';
import { useCallback } from 'react';
import { ActivityIndicator } from 'react-native';
import { request } from '../../bridge/client';
import { failureTitle } from '../../bridge/failure';
import { useResource } from '../../bridge/operations';
import { Action, Row } from '../../design/primitives/Action';
import { Group, Page } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { useLanguage } from '../../i18n/Language';

export function ServicesScreen({
  generation,
  back,
  speech,
}: {
  generation: string;
  back: () => void;
  speech: () => void;
}) {
  const { t } = useLanguage();
  const catalog = useResource(useCallback(() => request(generation, 'extensions'), [generation]));
  return (
    <Page
      title={t('services')}
      back={back}
      action={<Action label={t('refresh')} iconOnly icon={RefreshCw} onPress={catalog.refresh} />}
    >
      {catalog.loading && <ActivityIndicator accessibilityLabel={t('loading')} />}
      {!!catalog.error && <Text tone="danger">{t(failureTitle(catalog.error))}</Text>}
      {!catalog.loading && catalog.value?.length === 0 && (
        <Text tone="secondary">{t('extensionsEmpty')}</Text>
      )}
      {catalog.value?.map((service) => {
        const voice = service.interface.startsWith('speech@1.');
        return (
          <Group key={service.namespace}>
            <Row
              title={service.namespace}
              icon={voice ? AudioLines : Boxes}
              detail={[
                service.interface,
                t('actionsCount', { count: service.actions.length }),
              ].join(' · ')}
              onPress={voice ? speech : undefined}
            />
          </Group>
        );
      })}
    </Page>
  );
}
