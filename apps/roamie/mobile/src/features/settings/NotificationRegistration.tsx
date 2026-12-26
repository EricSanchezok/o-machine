// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Check from 'lucide-react-native/icons/check';
import { useState } from 'react';
import { native } from '../../bridge/client';
import {
  type NotificationDirectory,
  type NotificationOptions,
  notificationOptions,
} from '../../bridge/notifications';
import { useCommand } from '../../bridge/operations';
import { Action, Row } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { Group } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { size } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import type { MessageKey } from '../../i18n/locale';

const channelsByProvider = {
  huawei: 'notificationHuawei',
  honor: 'notificationHonor',
  xiaomi: 'notificationXiaomi',
  oppo: 'notificationOppo',
  vivo: 'notificationVivo',
  fcm: 'notificationGoogle',
  apns: 'notificationApple',
  unified_push: 'notificationUnified',
} as const satisfies Record<string, MessageKey>;

export function NotificationRegistration({
  directory,
  options,
  generation,
  machine,
  refresh,
  loading,
}: {
  directory: NotificationDirectory;
  options?: NotificationOptions;
  generation: string;
  machine: string;
  refresh: () => void;
  loading: boolean;
}) {
  const { t } = useLanguage();
  const { colors } = useTheme();
  const showDialog = useDialog();
  const { run, busy } = useCommand();
  const {
    lockedChannel,
    lockedNamespace,
    brokers,
    bound,
    channels,
    registered,
    needsSettings,
    pending,
    unavailable,
    message,
  } = options ?? notificationOptions(directory);
  const [selectedNamespace, setSelectedNamespace] = useState<string>();
  const [selectedChannel, setSelectedChannel] = useState<string | null>();
  const { device } = directory;
  const namespace =
    lockedNamespace ?? (brokers.length === 1 ? brokers[0].namespace : selectedNamespace);
  const distributor =
    lockedChannel !== undefined
      ? lockedChannel
      : channels.length === 1
        ? channels[0]
        : selectedChannel;
  const relay = brokers.find((item) => item.namespace === namespace);
  const provider = directory.selectedProvider ?? device.provider;
  function channelName(id: string) {
    return Object.hasOwn(channelsByProvider, id)
      ? t(channelsByProvider[id as keyof typeof channelsByProvider])
      : id;
  }
  function distributorName(id: string) {
    const names = directory.distributorNames;
    return names && Object.hasOwn(names, id) ? names[id] : undefined;
  }
  const chosen = directory.selectedDistributor;
  const waiting = busy || loading;
  const check = <Check color={colors.live} size={size.icon} />;
  function turnOff() {
    showDialog(t('notificationConfirmOff', { name: machine }), undefined, [
      { text: t('cancel'), style: 'cancel' },
      {
        text: t('notificationDisable'),
        style: 'destructive',
        onPress: () =>
          void run(async () => {
            const confirmed = await native.disableNotifications(generation);
            setSelectedChannel(undefined);
            setSelectedNamespace(undefined);
            refresh();
            if (!confirmed) showDialog(t('notificationDisabledLocally'));
          }),
      },
    ]);
  }
  return (
    <>
      {(bound || unavailable || needsSettings) && (
        <Text accessibilityLiveRegion="polite" variant="action" tone={registered ? 'live' : 'ink'}>
          {t(message)}
        </Text>
      )}
      {bound && relay ? (
        <Group title={t('notificationRelay')}>
          <Row
            title={relay.title}
            detail={relay.detail}
            trailing={registered ? check : undefined}
          />
        </Group>
      ) : (
        !bound &&
        !!brokers.length && (
          <Group title={t('notificationRelay')}>
            {brokers.map((item) => {
              const selected = item.namespace === namespace;
              return (
                <Row
                  key={item.namespace}
                  title={item.title}
                  detail={item.detail}
                  checked={selected}
                  disabled={waiting}
                  onPress={() => setSelectedNamespace(item.namespace)}
                />
              );
            })}
          </Group>
        )
      )}
      {(provider || channels.length > 0) && (
        <Group title={t('notificationChannel')}>
          {provider ? (
            <Row
              title={channelName(provider)}
              detail={chosen ? (distributorName(chosen) ?? chosen) : undefined}
              trailing={registered ? check : undefined}
            />
          ) : (
            channels.map((id) => {
              const selected = id === distributor;
              return (
                <Row
                  key={id ?? 'automatic'}
                  title={
                    id
                      ? (distributorName(id) ?? t('notificationUnified'))
                      : t('notificationAuto', {
                          channels: directory.automatic.map(channelName).join(' · '),
                        })
                  }
                  detail={id ?? undefined}
                  checked={selected}
                  disabled={waiting}
                  onPress={() => setSelectedChannel(id)}
                />
              );
            })
          )}
        </Group>
      )}
      {!registered && !needsSettings && !unavailable && !pending && (
        <>
          <Text variant="detail" tone="secondary">
            {t('notificationPrivacy')}
          </Text>
          <Action
            tone="primary"
            label={t(bound ? 'notificationRetry' : 'notificationEnable')}
            disabled={
              waiting || !relay || distributor === undefined || !channels.includes(distributor)
            }
            onPress={() => {
              if (!relay || distributor === undefined) return;
              void run(async () => {
                try {
                  await native.enableNotifications(generation, relay.namespace, distributor);
                } finally {
                  refresh();
                }
              });
            }}
          />
        </>
      )}
      {needsSettings && (!unavailable || (bound && directory.offline)) && (
        <>
          {!!unavailable && (
            <Text variant="detail" tone="secondary">
              {t('notificationPermission')}
            </Text>
          )}
          <Action
            tone="primary"
            label={t('openSettings')}
            onPress={() => native.openNotificationSettings()}
          />
        </>
      )}
      {bound && (
        <Action tone="danger" label={t('notificationDisable')} onPress={turnOff} disabled={busy} />
      )}
    </>
  );
}
