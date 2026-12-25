// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import RotateCw from 'lucide-react-native/icons/rotate-cw';
import { View } from 'react-native';
import { request } from '../../../bridge/client';
import { failureTitle } from '../../../bridge/failure';
import { useCommand } from '../../../bridge/operations';
import type { PendingFile, Upload } from '../../../bridge/types';
import { Action } from '../../../design/primitives/Action';
import { Text } from '../../../design/primitives/Text';
import { space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import { formatBytes } from '../../../i18n/locale';
import { AttachmentLabel } from '../../../media/Attachment';

// Both the chat row and the transfer list keep retry next to the file it owns.
export function StagedAttachment({
  generation,
  file,
  upload,
}: {
  generation: string;
  file?: PendingFile;
  upload?: Upload;
}) {
  const { t, language } = useLanguage();
  const { run, busy } = useCommand();
  const name = file?.name ?? t('attachment');
  let detail = file ? formatBytes(file.size_bytes, language) : t('queued');
  if (upload && !upload.error) {
    detail =
      upload.bytes >= upload.total
        ? t('verifyingUpload')
        : t('progress', { percent: Math.floor((100 * upload.bytes) / upload.total) });
  }

  return (
    <View style={{ gap: space.tiny }}>
      <AttachmentLabel name={name} mime={file?.mime ?? ''} detail={detail} />
      {!!upload?.error && (
        <>
          <Text tone="danger" variant="detail" style={{ paddingHorizontal: space.medium }}>
            {t(failureTitle(upload.error))}
          </Text>
          <Action
            icon={RotateCw}
            tone="surface"
            style={{ marginHorizontal: space.tiny, marginBottom: space.tiny }}
            busy={busy}
            label={t('retryNamedUpload', { name })}
            onPress={() =>
              run(() =>
                request(generation, 'retry_upload', {
                  message: upload.message,
                  attachment: upload.attachment,
                }),
              )
            }
          >
            <Text variant="action" style={{ flexShrink: 1 }}>
              {t('retryUpload')}
            </Text>
          </Action>
        </>
      )}
    </View>
  );
}
