// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Bell from 'lucide-react-native/icons/bell';
import HardDrive from 'lucide-react-native/icons/hard-drive';
import Images from 'lucide-react-native/icons/images';
import Volume2 from 'lucide-react-native/icons/volume-2';
import { useState } from 'react';
import { View } from 'react-native';
import { RoamieAvatar } from '../../avatar/RoamieAvatar';
import { blobPhoto, type Photo } from '../../bridge/photo';
import type { ActiveHome } from '../../bridge/types';
import { ActivityIcon, BotsIcon, CapabilitiesIcon, PreferencesIcon } from '../../design/glyphs';
import { Row } from '../../design/primitives/Action';
import { Group, Page } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { fileTypeLabel } from '../../i18n/locale';
import { PhotoTile } from '../../media/PhotoTile';
import { PhotoViewer, type SelectedPhoto } from '../../media/PhotoViewer';
import { conversationStatus } from './ConversationHeader';
import { ProgressChoice } from './progress/ProgressChoice';

type Props = {
  home: ActiveHome;
  visible: boolean;
  back: () => void;
  activity: () => void;
  bots: () => void;
  services: () => void;
  speech: () => void;
  notifications: () => void;
  machineSettings: () => void;
  diagnostics: () => void;
};

// The profile shows a sample of the loaded conversation. It does not page
// through the account, inspect another channel, or fetch remote originals.
function recentPhotos({ session }: ActiveHome, fallback: string) {
  const photos: Photo[] = [];
  for (let index = session.messages.length - 1; index >= 0; index--) {
    for (const part of session.messages[index].parts) {
      if (part.kind !== 'blob' || fileTypeLabel(part.blob.mime) !== 'fileImage') continue;
      const { blob_id } = part.blob;
      if (photos.some((photo) => photo.id === blob_id)) continue;
      photos.push(blobPhoto(session.generation, part.blob, fallback));
      if (photos.length === 8) return photos;
    }
  }
  return photos;
}

export function ConversationProfileScreen({
  home,
  visible,
  back,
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
  const photos = recentPhotos(home, t('fileImage'));
  const [viewer, setViewer] = useState<SelectedPhoto>();
  return (
    <Page title={t('conversationDetails')} back={back}>
      <View style={{ alignItems: 'center', gap: space.snug, paddingBottom: space.regular }}>
        <RoamieAvatar
          size={size.thumbnail + space.section}
          state={session.avatar}
          visible={visible && !viewer}
        />
        <Text variant="heading" style={{ textAlign: 'center' }}>
          {machine.label}
        </Text>
        <Text variant="detail" tone="secondary">
          {t(conversationStatus(session))}
        </Text>
      </View>
      <Group>
        {!!photos.length && (
          <Row
            title={t('recentPhotos')}
            icon={Images}
            testID="recent-photos"
            onPress={() => setViewer({ id: photos[0].id, index: 0 })}
            trailing={
              <View pointerEvents="none" style={{ flexDirection: 'row', gap: space.tiny }}>
                {photos.slice(0, 2).map((photo) => (
                  <PhotoTile key={photo.id} photo={photo} square={size.buttonFace} />
                ))}
              </View>
            }
          />
        )}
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
      {viewer && (
        <PhotoViewer
          photos={photos}
          selection={viewer}
          onSelect={setViewer}
          dismiss={() => setViewer(undefined)}
        />
      )}
    </Page>
  );
}
