// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import AudioLines from 'lucide-react-native/icons/audio-lines';
import BookOpen from 'lucide-react-native/icons/book-open';
import CalendarClock from 'lucide-react-native/icons/calendar-clock';
import ListChecks from 'lucide-react-native/icons/list-checks';
import Monitor from 'lucide-react-native/icons/monitor';
import Network from 'lucide-react-native/icons/network';
import RefreshCw from 'lucide-react-native/icons/refresh-cw';
import { useCallback } from 'react';
import { ActivityIndicator } from 'react-native';
import { botDisplayNames } from '../../bridge/botDirectory';
import { request } from '../../bridge/client';
import { failureTitle } from '../../bridge/failure';
import { useResource } from '../../bridge/operations';
import { serviceDirectoryRows, serviceKind } from '../../bridge/services';
import type { Bot, Service } from '../../bridge/types';
import { CapabilitiesIcon } from '../../design/glyphs';
import { Action, Row } from '../../design/primitives/Action';
import { EmptyState, Group, Page } from '../../design/primitives/Page';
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
  memory: BookOpen,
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
        <EmptyState title={t('extensionsEmpty')} />
      )}
      <Group>
        {serviceDirectoryRows(catalog.value ?? []).map(({ service, kind, detail }) => (
          <Row
            key={service.namespace}
            disclosure
            title={kind ? t(kind) : service.namespace}
            detail={detail}
            icon={kind ? icons[kind] : CapabilitiesIcon}
            onPress={() => open(service)}
          />
        ))}
      </Group>
    </Page>
  );
}

export function ServiceScreen({ bots, ...props }: ServiceProps & { bots: readonly Bot[] }) {
  const { t } = useLanguage();
  const { target, back } = props;
  switch (serviceKind(target)) {
    case 'todo':
      return <TodoScreen {...props} botNames={botDisplayNames(bots)} />;
    case 'scheduler':
      return <ScheduleScreen {...props} />;
    case 'memory':
      return <MemoryScreen {...props} />;
    case 'embodied':
      return <DevicesScreen {...props} botNames={botDisplayNames(bots)} />;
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
