// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import X from 'lucide-react-native/icons/x';
import { ScrollView, View } from 'react-native';
import type { Photo } from '../../../bridge/photo';
import type { LocalFile } from '../../../bridge/types';
import { Action } from '../../../design/primitives/Action';
import { ToggleRow } from '../../../design/primitives/ToggleRow';
import { useTheme } from '../../../design/Theme';
import { radius, size, space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import { fileTypeLabel, formatBytes } from '../../../i18n/locale';
import { Attachment } from '../media/Attachment';
import { PhotoTile } from '../media/PhotoTile';
import type { SelectedPhoto } from '../media/PhotoViewer';

type Props = {
  generation: string;
  files: LocalFile[];
  photos: Photo[];
  openPhoto: (selection: SelectedPhoto) => void;
  quality?: { original: boolean; change: (enabled: boolean) => void };
  remove: (file: LocalFile) => void;
  disabled: boolean;
};

export function draftPhotos(files: LocalFile[], generation: string): Photo[] {
  return files
    .filter((file) => fileTypeLabel(file.mime) === 'fileImage')
    .map(({ id, name, mime }) => ({ generation, kind: 'local', id, name, mime }));
}

export function DraftAttachments({
  generation,
  files,
  photos,
  openPhoto,
  quality,
  remove,
  disabled,
}: Props) {
  const { t, language } = useLanguage();
  const { colors } = useTheme();
  return (
    <>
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
          const index = photos.findIndex((photo) => photo.id === file.id);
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
                  id={file.id}
                  kind="local"
                  compact
                  name={file.name}
                  mime={file.mime}
                  detail={formatBytes(file.bytes, language)}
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
                open={(origin) => openPhoto({ id: file.id, index, origin })}
              />
              {close}
            </View>
          );
        })}
      </ScrollView>
      {quality && files.some((file) => file.photo) && (
        <ToggleRow
          title={t('original')}
          checked={quality.original}
          change={quality.change}
          disabled={disabled}
        />
      )}
    </>
  );
}
