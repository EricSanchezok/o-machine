// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Activity from 'lucide-react-native/icons/activity';
import Bot from 'lucide-react-native/icons/bot';
import Boxes from 'lucide-react-native/icons/boxes';
import ChevronRight from 'lucide-react-native/icons/chevron-right';
import MessagesSquare from 'lucide-react-native/icons/messages-square';
import MonitorSmartphone from 'lucide-react-native/icons/monitor-smartphone';
import Settings from 'lucide-react-native/icons/settings';
import SlidersHorizontal from 'lucide-react-native/icons/sliders-horizontal';
import Stethoscope from 'lucide-react-native/icons/stethoscope';
import type { ActiveHome } from '../bridge/types';
import { Row } from '../design/primitives/Action';
import { Group, Sheet } from '../design/primitives/Page';
import { useTheme } from '../design/Theme';
import { size } from '../design/tokens';
import { useLanguage } from '../i18n/Language';
import type { Destination } from './routes';

export function SideMenu({
  home,
  open,
  dismiss,
}: {
  home: ActiveHome;
  open: (route: Destination) => void;
  dismiss: () => void;
}) {
  const { t } = useLanguage();
  const { colors } = useTheme();
  const { machine } = home;
  return (
    <Sheet side title={t('appName')} dismiss={dismiss}>
      <Group>
        <Row
          icon={MonitorSmartphone}
          title={machine.label}
          detail={t('machines')}
          trailing={<ChevronRight color={colors.secondary} size={size.smallIcon} />}
          onPress={() => open('machines')}
        />
      </Group>
      <Group>
        <Row title={t('activity')} icon={Activity} onPress={() => open('activity')} />
        {machine.control && (
          <>
            <Row title={t('bots')} icon={Bot} onPress={() => open('bots')} />
            <Row title={t('channels')} icon={MessagesSquare} onPress={() => open('channels')} />
            <Row title={t('services')} icon={Boxes} onPress={() => open('services')} />
          </>
        )}
      </Group>
      <Group>
        {machine.control && (
          <Row
            title={t('machineSettings')}
            icon={SlidersHorizontal}
            onPress={() => open('machineSettings')}
          />
        )}
        <Row title={t('diagnostics')} icon={Stethoscope} onPress={() => open('diagnostics')} />
        <Row title={t('settings')} icon={Settings} onPress={() => open('settings')} />
      </Group>
    </Sheet>
  );
}
