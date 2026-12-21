// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ChevronRight from 'lucide-react-native/icons/chevron-right';
import Storage from 'lucide-react-native/icons/hard-drive';
import MonitorCog from 'lucide-react-native/icons/monitor-cog';
import { RoamieAvatar } from '../avatar/RoamieAvatar';
import type { ActiveHome } from '../bridge/types';
import {
  ActivityIcon,
  BotsIcon,
  CapabilitiesIcon,
  ConversationIcon,
  PreferencesIcon,
} from '../design/glyphs';
import { Action, Row } from '../design/primitives/Action';
import { Group } from '../design/primitives/Page';
import { Sheet } from '../design/primitives/Sheet';
import { Text } from '../design/primitives/Text';
import { useTheme } from '../design/Theme';
import { radius, size, space } from '../design/tokens';
import { useLanguage } from '../i18n/Language';
import type { Destination } from './routes';

export function SideMenu({
  home,
  open,
  dismiss,
  visible,
}: {
  home: ActiveHome;
  open: (route: Destination) => void;
  dismiss: () => void;
  visible: boolean;
}) {
  const { t } = useLanguage();
  const { colors } = useTheme();
  const { machine } = home;
  return (
    <Sheet side title={t('appName')} dismiss={dismiss}>
      <Action
        label={[machine.label, t('machines')].join(', ')}
        style={{
          justifyContent: 'flex-start',
          gap: space.medium,
          paddingHorizontal: space.medium,
          paddingVertical: space.small,
          borderRadius: radius.bubble,
          backgroundColor: colors.surface,
        }}
        onPress={() => open('machines')}
      >
        <RoamieAvatar visible={visible} size={size.action} />
        <Text variant="title" numberOfLines={2} style={{ flex: 1 }}>
          {machine.label}
        </Text>
        <ChevronRight color={colors.secondary} size={size.smallIcon} />
      </Action>
      <Group>
        <Row title={t('activity')} icon={ActivityIcon} onPress={() => open('activity')} />
        {machine.control && (
          <>
            <Row title={t('bots')} icon={BotsIcon} onPress={() => open('bots')} />
            <Row title={t('channels')} icon={ConversationIcon} onPress={() => open('channels')} />
            <Row title={t('services')} icon={CapabilitiesIcon} onPress={() => open('services')} />
          </>
        )}
      </Group>
      <Group>
        {machine.control && (
          <Row
            title={t('machineSettings')}
            icon={MonitorCog}
            onPress={() => open('machineSettings')}
          />
        )}
        <Row title={t('diagnostics')} icon={Storage} onPress={() => open('diagnostics')} />
        <Row title={t('settings')} icon={PreferencesIcon} onPress={() => open('settings')} />
      </Group>
    </Sheet>
  );
}
