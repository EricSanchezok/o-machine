// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import X from 'lucide-react-native/icons/x';
import { ScrollView, View } from 'react-native';
import type { Photo } from '../../../bridge/photo';
import { Action } from '../../../design/primitives/Action';
import { useTheme } from '../../../design/Theme';
import { radius, size, space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import { formatBytes } from '../../../i18n/locale';
import { Attachment } from '../../../media/Attachment';
import { fileKind, fileTypeLabel } from '../../../media/fileType';
import { PhotoTile } from '../../../media/PhotoTile';
import type { SelectedPhoto } from '../../../media/PhotoViewer';
import type { DraftFile } from './draftFiles';

type Props = {
  generation: string;
  files: DraftFile[];
  photos: Photo[];
  openPhoto: (selection: SelectedPhoto) => void;
  remove: (file: DraftFile) => void;
  disabled: boolean;
};

function isPhoto(file: DraftFile) {
  return fileKind(file.mime) === 'image';
}

export function draftPhotos(files: DraftFile[], generation: string): Photo[] {
  return files.filter(isPhoto).map((file) => ({
    generation,
    kind: 'position' in file ? 'blob' : 'local',
    id: 'blobId' in file ? file.blobId : file.id,
    name: file.name,
    mime: file.mime,
  }));
}

export function DraftAttachments({
  generation,
  files,
  photos,
  openPhoto,
  remove,
  disabled,
}: Props) {
  const { t, language } = useLanguage();
  const { colors } = useTheme();
  const photoFiles = files.filter(isPhoto);
  return (
    <ScrollView
      horizontal
      keyboardShouldPersistTaps="handled"
      showsHorizontalScrollIndicator={false}
      contentContainerStyle={{
        paddingHorizontal: space.small,
        gap: space.small,
        alignItems: 'center',
      }}
    >
      {files.map((file) => {
        const index = photoFiles.indexOf(file);
        const close = (
          <Action
            label={t('removeFile', { name: file.name })}
            onPress={() => remove(file)}
            disabled={disabled}
            tone="primary"
            icon={X}
            iconOnly
            insetIcon
          />
        );
        if (index < 0)
          return (
            <View key={file.id} style={{ width: size.menu }}>
              <Attachment
                generation={generation}
                id={'blobId' in file ? file.blobId : file.id}
                kind={'position' in file ? 'blob' : 'local'}
                compact
                name={file.name}
                mime={file.mime}
                detail={
                  'bytes' in file ? formatBytes(file.bytes, language) : t(fileTypeLabel(file.mime))
                }
                trailing={close}
              />
            </View>
          );
        return (
          <View
            key={file.id}
            style={{
              flexDirection: 'row',
              alignItems: 'center',
              borderRadius: radius.medium,
              backgroundColor: colors.raised,
            }}
          >
            <PhotoTile
              photo={photos[index]}
              square={size.thumbnail}
              open={(origin) => openPhoto({ id: photos[index].id, index, origin })}
            />
            {close}
          </View>
        );
      })}
    </ScrollView>
  );
}
