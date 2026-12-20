// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { Check, Plus, Trash2 } from 'lucide-react-native';
import { View } from 'react-native';
import { native } from '../../bridge/client';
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
  function remove(machine: Machine) {
    showDialog(t('disconnect'), t('removeConfirmation', { name: machine.display_name }), [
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
        <Text tone="secondary">{t(home.failure ? 'expired' : 'chooseMachine')}</Text>
      )}
      {home.machines.map((machine) => {
        const current = machine.instance_id === home.active && !!home.session;
        return (
          <Group key={machine.instance_id}>
            <View style={{ flexDirection: 'row', alignItems: 'center', paddingRight: space.small }}>
              <Row
                title={machine.display_name}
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
