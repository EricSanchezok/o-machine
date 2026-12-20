// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import AudioLines from 'lucide-react-native/icons/audio-lines';
import Boxes from 'lucide-react-native/icons/boxes';
import Brain from 'lucide-react-native/icons/brain';
import CalendarClock from 'lucide-react-native/icons/calendar-clock';
import ListChecks from 'lucide-react-native/icons/list-checks';
import Monitor from 'lucide-react-native/icons/monitor';
import Network from 'lucide-react-native/icons/network';
import RefreshCw from 'lucide-react-native/icons/refresh-cw';
import { useCallback } from 'react';
import { ActivityIndicator } from 'react-native';
import { request } from '../../bridge/client';
import { failureTitle } from '../../bridge/failure';
import { useResource } from '../../bridge/operations';
import { serviceKind } from '../../bridge/services';
import type { Service } from '../../bridge/types';
import { Action, Row } from '../../design/primitives/Action';
import { Group, Page } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { useLanguage } from '../../i18n/Language';
import { DevicesScreen } from './DevicesScreen';
import { MemoryScreen } from './MemoryScreen';
import { ScheduleScreen } from './ScheduleScreen';
import { ServersScreen } from './ServersScreen';
import type { ServiceProps } from './ServicePage';
import { TodoScreen } from './TodoScreen';

const icons = {
  speech: AudioLines,
  todo: ListChecks,
  scheduler: CalendarClock,
  memory: Brain,
  mcp: Network,
  embodied: Monitor,
};

export function ServicesScreen({
  generation,
  back,
  open,
}: {
  generation: string;
  back: () => void;
  open: (service: Service) => void;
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
      <Group>
        {catalog.value?.map((service) => {
          const kind = serviceKind(service);
          return (
            <Row
              key={service.namespace}
              title={kind ? t(kind) : service.namespace}
              detail={kind ? service.namespace : service.interface}
              icon={kind ? icons[kind] : Boxes}
              onPress={() => open(service)}
            />
          );
        })}
      </Group>
    </Page>
  );
}

export function ServiceScreen(props: ServiceProps) {
  const { t } = useLanguage();
  const { target, back } = props;
  switch (serviceKind(target)) {
    case 'todo':
      return <TodoScreen {...props} />;
    case 'scheduler':
      return <ScheduleScreen {...props} />;
    case 'memory':
      return <MemoryScreen {...props} />;
    case 'embodied':
      return <DevicesScreen {...props} />;
    case 'mcp':
      return <ServersScreen {...props} />;
    default:
      return (
        <Page title={t('serviceInfo')} back={back}>
          <Text variant="title">{target.namespace}</Text>
          <Text>{target.interface}</Text>
          <Text tone="secondary">{t('serviceUnavailable')}</Text>
          <Text>{t('actionsCount', { count: target.actions.length })}</Text>
          <Text selectable>{target.actions.join(' · ')}</Text>
        </Page>
      );
  }
}
