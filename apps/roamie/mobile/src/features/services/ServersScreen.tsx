// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useCallback } from 'react';
import { View } from 'react-native';
import { service } from '../../bridge/client';
import { useCommand, useResource } from '../../bridge/operations';
import type { ServerState, ServiceOperations } from '../../bridge/services';
import { Row } from '../../design/primitives/Action';
import { Group } from '../../design/primitives/Page';
import { Sheet } from '../../design/primitives/Sheet';
import { Text } from '../../design/primitives/Text';
import { space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import type { MessageKey } from '../../i18n/locale';
import { ServicePage, type ServiceProps } from './ServicePage';
import { useServiceDetail } from './useServiceDetail';

const labels = {
  disabled: 'serverDisabled',
  connecting: 'connecting',
  ready: 'serverReady',
  needs_auth: 'serverAuth',
  pin_mismatch: 'serverPin',
  degraded: 'serverDegraded',
  circuit_open: 'serverPaused',
} as const satisfies Record<ServerState, MessageKey>;

export function ServersScreen({ generation, target, back }: ServiceProps) {
  const { namespace } = target;
  const canInspect = target.actions.includes('get');
  const { t } = useLanguage();
  const { run, busy } = useCommand();
  const source = useResource(
    useCallback(() => service(generation, namespace, 'list_servers'), [generation, namespace]),
  );
  const [detail, setDetail] = useServiceDetail<{
    name: string;
    tools: ServiceOperations['list_tools'][1];
  }>(source);
  return (
    <ServicePage
      title={t('mcp')}
      back={back}
      target={target}
      emptyMessage={!source.value?.length ? t('noServers') : undefined}
      source={source}
    >
      <Group>
        {source.value?.map((server) => (
          <Row
            key={server.name}
            title={server.name}
            disabled={busy}
            disclosure={canInspect}
            detail={[
              t(labels[server.state]),
              t('serverTools', { count: server.tools_count }),
              server.filtered_tools_count > 0
                ? t('serverFiltered', { count: server.filtered_tools_count })
                : null,
            ]
              .filter(Boolean)
              .join(' · ')}
            onPress={
              canInspect
                ? () =>
                    run(async () => {
                      const tools = await service(generation, namespace, 'list_tools', {
                        server: server.name,
                      });
                      setDetail({ name: server.name, tools });
                    })
                : undefined
            }
          />
        ))}
      </Group>
      {detail && (
        <Sheet title={detail.name} dismiss={() => setDetail(undefined)}>
          {!detail.tools.length && <Text tone="secondary">{t('empty')}</Text>}
          {detail.tools.map((tool) => (
            <View style={{ gap: space.tiny, padding: space.medium }} key={tool.name}>
              <Text>{tool.name}</Text>
              <Text tone={tool.mounted ? 'live' : 'secondary'} variant="detail">
                {t(tool.mounted ? 'toolMounted' : 'toolFiltered')}
              </Text>
            </View>
          ))}
        </Sheet>
      )}
    </ServicePage>
  );
}
