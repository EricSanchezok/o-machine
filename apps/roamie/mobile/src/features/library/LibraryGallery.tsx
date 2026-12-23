// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import MessageCircle from 'lucide-react-native/icons/message-circle';
import Paperclip from 'lucide-react-native/icons/paperclip';
import RotateCw from 'lucide-react-native/icons/rotate-cw';
import { useEffect, useMemo } from 'react';
import { blobPhoto } from '../../bridge/photo';
import type { LibraryItem } from '../../bridge/types';
import { useLanguage } from '../../i18n/Language';
import type { PhotoAction } from '../../media/PhotoActions';
import { PhotoViewer, type SelectedPhoto } from '../../media/PhotoViewer';
import type { useLibrary } from './useLibrary';

export function LibraryGallery({
  generation,
  album,
  selection,
  onSelect,
  dismiss,
  attach,
  showMessage,
}: {
  generation: string;
  album: ReturnType<typeof useLibrary>['album'];
  selection: SelectedPhoto;
  onSelect: (photo: SelectedPhoto) => void;
  dismiss: () => void;
  attach?: (item: LibraryItem) => void;
  showMessage: (eventId: string) => void;
}) {
  const { t } = useLanguage();
  const { items, next, more, loading, failed, retry } = album;
  const photos = useMemo(
    () => items.map(({ blob }) => blobPhoto(generation, blob, t('fileImage'))),
    [items, generation, t],
  );
  const selected = items[selection.index];
  const nearEnd = !!next && selection.index + 3 >= photos.length;
  useEffect(() => {
    if (nearEnd && !loading && !failed) more();
  }, [nearEnd, loading, failed, more]);

  const menu: PhotoAction[] = [];
  if (attach)
    menu.push({
      icon: Paperclip,
      label: t('useInChat'),
      testID: 'photo-attach',
      onPress: () => attach(selected),
    });
  menu.push({
    icon: MessageCircle,
    label: t('showInChat'),
    testID: 'photo-source',
    onPress: () => showMessage(selected.position.event_id),
  });
  return (
    <PhotoViewer
      photos={photos}
      selection={selection}
      onSelect={onSelect}
      dismiss={dismiss}
      hasMore={!!next}
      loadingMore={loading}
      primaryAction={
        nearEnd && failed
          ? {
              icon: RotateCw,
              label: t('retryMorePhotos'),
              testID: 'photo-page-retry',
              onPress: retry,
            }
          : undefined
      }
      menuActions={menu}
    />
  );
}
