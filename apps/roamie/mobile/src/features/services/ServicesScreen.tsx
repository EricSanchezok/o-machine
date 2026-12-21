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
import { useCallback, useState } from 'react';
import { ActivityIndicator } from 'react-native';
import { request } from '../../bridge/client';
import { failureTitle } from '../../bridge/failure';
import { useResource } from '../../bridge/operations';
import { serviceDirectoryRows, serviceKind } from '../../bridge/services';
import type { Bot, Service } from '../../bridge/types';
import { CapabilitiesIcon } from '../../design/glyphs';
import { Action, Row } from '../../design/primitives/Action';
import { EmptyState, Group, Page } from '../../design/primitives/Page';
import { Sheet } from '../../design/primitives/Sheet';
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
      action={
        <Action
          label={t('refresh')}
          iconOnly
          icon={RefreshCw}
          disabled={catalog.loading}
          onPress={catalog.refresh}
        />
      }
    >
      {catalog.loading && <ActivityIndicator accessibilityLabel={t('loading')} />}
      {!!catalog.error && <Text tone="danger">{t(failureTitle(catalog.error))}</Text>}
      {!catalog.loading && catalog.value?.length === 0 && (
        <EmptyState title={t('extensionsEmpty')} />
      )}
      <Group>
        {serviceDirectoryRows(catalog.loading ? [] : (catalog.value ?? [])).map(
          ({ service, kind, detail }) => (
            <Row
              key={service.namespace}
              disclosure
              title={kind ? t(kind) : service.namespace}
              detail={kind ? detail : t('serviceReadOnly')}
              icon={kind ? icons[kind] : CapabilitiesIcon}
              onPress={() => open(service)}
            />
          ),
        )}
      </Group>
    </Page>
  );
}

export function ServiceScreen({ bots, ...props }: ServiceProps & { bots: readonly Bot[] }) {
  const { target, back } = props;
  switch (serviceKind(target)) {
    case 'todo':
      return <TodoScreen {...props} bots={bots} />;
    case 'scheduler':
      return <ScheduleScreen {...props} />;
    case 'memory':
      return <MemoryScreen {...props} />;
    case 'embodied':
      return <DevicesScreen {...props} bots={bots} />;
    case 'mcp':
      return <ServersScreen {...props} />;
    default:
      return <ServiceInfo target={target} back={back} />;
  }
}

function ServiceInfo({ target, back }: Pick<ServiceProps, 'target' | 'back'>) {
  const { t } = useLanguage();
  const [showActions, setShowActions] = useState(false);
  return (
    <Page title={t('serviceInfo')} back={back}>
      <Text variant="title" selectable>
        {target.namespace}
      </Text>
      <Text variant="detail" tone="secondary">
        {t('serviceUnavailable')}
      </Text>
      <Group>
        <Row title={t('serviceInterface')} detail={target.interface} />
        {target.actions.length > 0 && (
          <Row title={t('serviceActions')} disclosure onPress={() => setShowActions(true)} />
        )}
      </Group>
      {showActions && (
        <Sheet title={t('serviceActions')} dismiss={() => setShowActions(false)}>
          <Text selectable>{target.actions.join('\n')}</Text>
        </Sheet>
      )}
    </Page>
  );
}
