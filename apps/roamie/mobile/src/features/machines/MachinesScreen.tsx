// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Check from 'lucide-react-native/icons/check';
import Plus from 'lucide-react-native/icons/plus';
import Trash2 from 'lucide-react-native/icons/trash';
import { View } from 'react-native';
import { native } from '../../bridge/client';
import { failureTitle } from '../../bridge/failure';
import { useCommand } from '../../bridge/operations';
import type { Home, Machine } from '../../bridge/types';
import { Action, Row } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { Group, Page } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';

export function MachinesScreen({
  home,
  back,
  add,
  selected,
}: {
  home: Home;
  back?: () => void;
  add: () => void;
  selected: () => void;
}) {
  const { t } = useLanguage();
  const showDialog = useDialog();
  const { colors } = useTheme();
  const { run, busy } = useCommand();
  const failure = home.failure && failureTitle(home.failure);

  function abandonQueue(machine: Machine, count: number) {
    showDialog(t('abandonBlocked', { count }), t('confirmAbandon', { name: machine.label }), [
      { text: t('cancel'), style: 'cancel' },
      {
        text: t('discard'),
        style: 'destructive',
        onPress: () => run(() => native.abandonBlockedOutbox(machine.instance_id, count)),
      },
    ]);
  }

  function remove(machine: Machine) {
    showDialog(t('disconnect'), t('removeConfirmation', { name: machine.label }), [
      { text: t('cancel'), style: 'cancel' },
      {
        text: t('remove'),
        style: 'destructive',
        onPress: () => run(() => native.removePairing(machine.instance_id)),
      },
    ]);
  }
  return (
    <Page title={t('machines')} back={back}>
      {!home.session && (
        <Text tone="secondary">
          {t(failure && failure !== 'expired' ? failure : 'chooseMachine')}
        </Text>
      )}
      {home.machines.map((machine) => {
        const blockedCount = machine.blocked_outbox_count;
        if (blockedCount != null) {
          return (
            <Group key={machine.instance_id}>
              <View style={{ padding: space.regular, gap: space.small }}>
                <Text variant="action">{machine.label}</Text>
                <Text variant="detail">{t('closedConnection')}</Text>
                <Text variant="caption" tone="secondary" selectable>
                  {machine.machine_id}
                </Text>
              </View>
              {blockedCount > 0 ? (
                <Action
                  label={t('abandonBlocked', { count: blockedCount })}
                  disabled={busy}
                  tone="danger"
                  onPress={() => abandonQueue(machine, blockedCount)}
                />
              ) : (
                <Action
                  label={t('disconnect')}
                  icon={Trash2}
                  disabled={busy}
                  tone="danger"
                  onPress={() => remove(machine)}
                />
              )}
            </Group>
          );
        }
        const current = machine.instance_id === home.active && !!home.session;
        return (
          <Group key={machine.instance_id}>
            <View style={{ flexDirection: 'row', alignItems: 'center', paddingRight: space.small }}>
              <Row
                title={machine.label}
                style={{ flex: 1 }}
                disabled={busy}
                accessibilityState={{ selected: current }}
                detail={t(machine.control ? 'full' : 'limited')}
                trailing={current && <Check color={colors.live} size={size.icon} />}
                onPress={() =>
                  run(async () => {
                    if (!current) await native.activate(machine.instance_id);
                    selected();
                  })
                }
              />
              <Action
                label={t('disconnect')}
                disabled={busy}
                iconOnly
                icon={Trash2}
                tone="danger"
                onPress={() => remove(machine)}
              />
            </View>
            <Text
              variant="caption"
              tone="secondary"
              selectable
              style={{ paddingHorizontal: space.regular, paddingBottom: space.regular }}
            >
              {machine.machine_id}
            </Text>
          </Group>
        );
      })}
      <Action label={t('newMachine')} tone="primary" disabled={busy} icon={Plus} onPress={add} />
    </Page>
  );
}
