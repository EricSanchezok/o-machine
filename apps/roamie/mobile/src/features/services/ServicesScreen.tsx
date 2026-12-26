// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import AudioLines from 'lucide-react-native/icons/audio-lines';
import Bell from 'lucide-react-native/icons/bell';
import BookOpen from 'lucide-react-native/icons/book-open';
import CalendarClock from 'lucide-react-native/icons/calendar-clock';
import Folder from 'lucide-react-native/icons/folder';
import ListChecks from 'lucide-react-native/icons/list-checks';
import MapPin from 'lucide-react-native/icons/map-pin';
import Monitor from 'lucide-react-native/icons/monitor';
import Network from 'lucide-react-native/icons/network';
import RefreshCw from 'lucide-react-native/icons/refresh-cw';
import { useCallback } from 'react';
import { ActivityIndicator } from 'react-native';
import { request } from '../../bridge/client';
import { failureTitle } from '../../bridge/failure';
import { useResource } from '../../bridge/operations';
import { type ServiceDestination, serviceDirectoryRows } from '../../bridge/services';
import type { Bot, Service } from '../../bridge/types';
import { CapabilitiesIcon } from '../../design/glyphs';
import { Action, Row } from '../../design/primitives/Action';
import { EmptyState, Group, Page } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { useLanguage } from '../../i18n/Language';
import { DevicesScreen } from './DevicesScreen';
import { LocationScreen } from './LocationScreen';
import { MemoryScreen } from './MemoryScreen';
import { ScheduleScreen } from './ScheduleScreen';
import { ServersScreen } from './ServersScreen';
import type { ServiceProps } from './ServicePage';
import { TodoScreen } from './TodoScreen';

const icons = {
  location: MapPin,
  push: Bell,
  workspace: Folder,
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
  open: (service: Service, kind: ServiceDestination) => void;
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
          ({ service, kind, title, detail }) => {
            const destination = kind === 'workspace' ? null : kind;
            return (
              <Row
                key={service.namespace}
                disclosure={!!destination}
                title={kind ? t(kind) : (title ?? service.namespace)}
                detail={
                  kind === 'workspace'
                    ? [detail, t('workspaceAccess')].filter(Boolean).join(' · ')
                    : kind
                      ? detail
                      : t('serviceUnavailable')
                }
                icon={kind ? icons[kind] : CapabilitiesIcon}
                onPress={destination ? () => open(service, destination) : undefined}
              />
            );
          },
        )}
      </Group>
    </Page>
  );
}

export function ServiceScreen({
  bots,
  kind,
  ...props
}: ServiceProps & {
  bots: readonly Bot[];
  kind: Exclude<ServiceDestination, 'push' | 'speech'>;
}) {
  switch (kind) {
    case 'location':
      return <LocationScreen back={props.back} />;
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
  }
}
