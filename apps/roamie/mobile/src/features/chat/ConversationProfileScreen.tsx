// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Bell from 'lucide-react-native/icons/bell';
import HardDrive from 'lucide-react-native/icons/hard-drive';
import Volume2 from 'lucide-react-native/icons/volume-2';
import { View } from 'react-native';
import { RoamieAvatar } from '../../avatar/RoamieAvatar';
import type { ActiveHome } from '../../bridge/types';
import {
  ActivityIcon,
  BotsIcon,
  CapabilitiesIcon,
  LibraryIcon,
  PreferencesIcon,
} from '../../design/glyphs';
import { Row } from '../../design/primitives/Action';
import { Group, Page } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { conversationStatus } from './ConversationHeader';
import { ProgressChoice } from './progress/ProgressChoice';

type Props = {
  home: ActiveHome;
  visible: boolean;
  back: () => void;
  library: () => void;
  activity: () => void;
  bots: () => void;
  services: () => void;
  speech: () => void;
  notifications: () => void;
  machineSettings: () => void;
  diagnostics: () => void;
};

export function ConversationProfileScreen({
  home,
  visible,
  back,
  library,
  activity,
  bots,
  services,
  speech,
  notifications,
  machineSettings,
  diagnostics,
}: Props) {
  const { t } = useLanguage();
  const { machine, session } = home;
  return (
    <Page title={t('conversationDetails')} back={back}>
      <View style={{ alignItems: 'center', gap: space.snug, paddingBottom: space.regular }}>
        <RoamieAvatar
          size={size.thumbnail + space.section}
          state={session.avatar}
          visible={visible}
        />
        <Text variant="heading" style={{ textAlign: 'center' }}>
          {machine.label}
        </Text>
        <Text variant="detail" tone="secondary">
          {t(conversationStatus(session))}
        </Text>
      </View>
      <Group>
        <Row
          disclosure
          title={t('library')}
          icon={LibraryIcon}
          testID="open-library"
          onPress={library}
        />
        <Row disclosure icon={ActivityIcon} title={t('activity')} onPress={activity} />
        {machine.control && (
          <>
            <Row disclosure icon={BotsIcon} title={t('bots')} onPress={bots} />
            <Row disclosure icon={CapabilitiesIcon} title={t('services')} onPress={services} />
          </>
        )}
      </Group>
      <Group>
        {machine.control && (
          <>
            <Row disclosure icon={Volume2} title={t('speech')} onPress={speech} />
            <Row
              disclosure
              icon={PreferencesIcon}
              title={t('machineSettings')}
              onPress={machineSettings}
            />
          </>
        )}
        <Row disclosure icon={Bell} title={t('notifications')} onPress={notifications} />
        <Row disclosure icon={HardDrive} title={t('diagnostics')} onPress={diagnostics} />
      </Group>
      <Group>
        <ProgressChoice home={home} bot={null} />
      </Group>
    </Page>
  );
}
