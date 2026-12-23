// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import MessageCircle from 'lucide-react-native/icons/message-circle';
import Paperclip from 'lucide-react-native/icons/paperclip';
import { useEffect, useMemo } from 'react';
import { blobPhoto } from '../../bridge/photo';
import type { AttachmentPage, LibraryItem } from '../../bridge/types';
import { useLanguage } from '../../i18n/Language';
import { PhotoViewer, type SelectedPhoto } from '../../media/PhotoViewer';
import { useLibrary } from './useLibrary';

// Start with the grid's occurrences and continue the same search past its
// cursor, reading photos only. Neither the grid nor its scroll position
// needs to change while viewing a long sequence from the mixed list.
export function LibraryGallery({
  generation,
  search,
  initial,
  selection,
  onSelect,
  dismiss,
  attach,
  showMessage,
}: {
  generation: string;
  search: string;
  initial: AttachmentPage;
  selection: SelectedPhoto;
  onSelect: (photo: SelectedPhoto) => void;
  dismiss: () => void;
  attach?: (item: LibraryItem) => void;
  showMessage: (eventId: string) => void;
}) {
  const { t } = useLanguage();
  const { items, next, more } = useLibrary({ generation, category: 'photo', search, initial });
  const photos = useMemo(
    () => items.map(({ blob }) => blobPhoto(generation, blob, t('fileImage'))),
    [items, generation, t],
  );
  useEffect(() => {
    if (next && selection.index + 3 >= photos.length) more();
  }, [next, selection.index, photos.length, more]);
  const selected = items[selection.index];
  return (
    <PhotoViewer
      photos={photos}
      selection={selection}
      onSelect={onSelect}
      dismiss={dismiss}
      menuActions={[
        ...(attach
          ? [
              {
                icon: Paperclip,
                label: t('useInChat'),
                testID: 'photo-attach',
                onPress: () => attach(selected),
              },
            ]
          : []),
        {
          icon: MessageCircle,
          label: t('showInChat'),
          testID: 'photo-source',
          onPress: () => showMessage(selected.position.event_id),
        },
      ]}
    />
  );
}
