// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Check from 'lucide-react-native/icons/check';
import Copy from 'lucide-react-native/icons/copy';
import Plus from 'lucide-react-native/icons/plus';
import Trash2 from 'lucide-react-native/icons/trash';
import { useWindowDimensions, View } from 'react-native';
import { native } from '../../bridge/client';
import { failureTitle } from '../../bridge/failure';
import { isSelectableMachine } from '../../bridge/home';
import { useCommand, useCopyText } from '../../bridge/operations';
import type { Home, Machine } from '../../bridge/types';
import { PreferencesIcon } from '../../design/glyphs';
import { Action, Row } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { Group, Page } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { isNarrowColumn, size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';

export function MachinesScreen({
  home,
  back,
  add,
  selected,
  settings,
  cancelShare,
}: {
  home: Home;
  back?: () => void;
  add: () => void;
  selected: () => void;
  settings?: () => void;
  cancelShare?: () => void;
}) {
  const { t } = useLanguage();
  const showDialog = useDialog();
  const { colors } = useTheme();
  const { run, busy } = useCommand();
  const { width, fontScale } = useWindowDimensions();
  const stacked = isNarrowColumn(width, fontScale);
  const failure = home.failure && failureTitle(home.failure);
  const machines = cancelShare ? home.machines.filter(isSelectableMachine) : home.machines;
  const prompt = machines.some(isSelectableMachine) ? 'chooseMachine' : null;
  const instruction = failure && failure !== 'expired' ? failure : prompt;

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

  function removalLabel(machine: Machine) {
    return t(isSelectableMachine(machine) ? 'removePairing' : 'removeClosedPairing', {
      name: machine.label,
    });
  }

  function remove(machine: Machine) {
    showDialog(removalLabel(machine), t('removeConfirmation'), [
      { text: t('cancel'), style: 'cancel' },
      {
        text: t('remove'),
        style: 'destructive',
        onPress: () => run(() => native.removePairing(machine.instance_id)),
      },
    ]);
  }

  return (
    <Page
      title={t('machines')}
      back={back}
      action={
        settings && (
          <Action iconOnly icon={PreferencesIcon} label={t('settings')} onPress={settings} />
        )
      }
    >
      {!home.session && instruction && <Text tone="secondary">{t(instruction)}</Text>}
      {machines.map((machine) => {
        const selectable = isSelectableMachine(machine);
        const current = selectable && machine.instance_id === home.active && !!home.session;
        const pending = machine.blocked_outbox_count ?? 0;
        const detail = selectable ? (machine.control ? 'full' : 'limited') : 'closedConnection';
        function select() {
          void run(async () => {
            if (!current) await native.activate(machine.instance_id);
            selected();
          });
        }
        return (
          <Group key={machine.instance_id}>
            <View style={stacked ? undefined : { flexDirection: 'row', alignItems: 'center' }}>
              <Row
                title={machine.label}
                style={stacked ? undefined : { flex: 1 }}
                disabled={selectable && busy}
                accessibilityState={{ selected: current }}
                detail={t(detail)}
                trailing={current && <Check color={colors.live} size={size.icon} />}
                onPress={selectable ? select : undefined}
              />
              {!cancelShare && (
                <View
                  style={{
                    flexDirection: 'row',
                    justifyContent: stacked ? 'space-between' : 'flex-end',
                    paddingHorizontal: space.small,
                  }}
                >
                  <CopyMachineId machine={machine} showLabel={stacked} />
                  {pending === 0 && (
                    <Action
                      label={removalLabel(machine)}
                      disabled={busy}
                      iconOnly
                      icon={Trash2}
                      tone="subtle"
                      onPress={() => remove(machine)}
                    />
                  )}
                </View>
              )}
            </View>
            {pending > 0 && (
              <Action
                label={t('abandonBlocked', { count: pending })}
                disabled={busy}
                tone="danger"
                onPress={() => abandonQueue(machine, pending)}
              />
            )}
          </Group>
        );
      })}
      {cancelShare ? (
        <Action label={t('cancelShare')} onPress={cancelShare} />
      ) : (
        <Action label={t('pairMachine')} tone="primary" disabled={busy} icon={Plus} onPress={add} />
      )}
    </Page>
  );
}

function CopyMachineId({ machine, showLabel }: { machine: Machine; showLabel?: boolean }) {
  const { t } = useLanguage();
  const { copied, copy } = useCopyText(machine.machine_id);
  return (
    <Action
      iconOnly={!showLabel}
      tone="subtle"
      icon={copied ? Check : Copy}
      label={copied ? t('copied') : t('copyMachineId', { name: machine.label })}
      accessibilityLiveRegion="polite"
      onPress={copy}
    >
      {showLabel ? (
        <Text variant="detail" tone="secondary">
          {t(copied ? 'copied' : 'copyId')}
        </Text>
      ) : undefined}
    </Action>
  );
}
