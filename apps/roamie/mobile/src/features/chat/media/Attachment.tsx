// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Music2 from 'lucide-react-native/icons/eighth-note';
import FileText from 'lucide-react-native/icons/file-text';
import ImageIcon from 'lucide-react-native/icons/image';
import Play from 'lucide-react-native/icons/play';
import RotateCw from 'lucide-react-native/icons/rotate-cw';
import { type ReactNode, useMemo, useState } from 'react';
import { View } from 'react-native';
import { native, request } from '../../../bridge/client';
import { failureTitle } from '../../../bridge/failure';
import { useCommand } from '../../../bridge/operations';
import { NativePhoto, type PhotoIdentity } from '../../../bridge/photo';
import type { PendingFile, Upload } from '../../../bridge/types';
import { Action, type ActionAlternatives } from '../../../design/primitives/Action';
import { Text } from '../../../design/primitives/Text';
import { useTheme } from '../../../design/Theme';
import { radius, size, space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import { formatBytes } from '../../../i18n/locale';

type Props = PhotoIdentity & {
  name: string;
  mime: string;
  detail: string;
  compact?: boolean;
  trailing?: ReactNode;
  alternatives?: ActionAlternatives;
};

export function Attachment({
  generation,
  kind,
  id,
  name,
  mime,
  detail,
  compact,
  trailing,
  alternatives,
}: Props) {
  const { colors } = useTheme();
  const { run, busy } = useCommand();
  const source = useMemo(() => ({ generation, kind, id }), [generation, kind, id]);
  const [loaded, setLoaded] = useState<PhotoIdentity>();
  const thumbnailVisible = source === loaded;
  return (
    <View
      style={{
        flexDirection: 'row',
        alignItems: 'center',
        backgroundColor: colors.raised,
        borderRadius: radius.medium,
        paddingRight: trailing ? space.tiny : 0,
      }}
    >
      <Action
        {...alternatives}
        label={[name, detail].join(', ')}
        busy={busy}
        onPress={() => run(() => native.openFile(generation, kind, id, mime, name))}
        style={{
          flex: 1,
          flexDirection: compact ? 'row' : 'column',
          alignItems: compact ? 'center' : 'stretch',
          justifyContent: 'flex-start',
          borderRadius: radius.medium,
          gap: 0,
        }}
      >
        {mime.startsWith('image/') && (
          <NativePhoto
            key={JSON.stringify([generation, kind, id])}
            source={source}
            pointerEvents="none"
            style={
              thumbnailVisible
                ? {
                    width: compact ? size.bar : '100%',
                    height: compact ? size.bar : undefined,
                    aspectRatio: compact ? undefined : 1.45,
                    maxHeight: size.attachmentPreview,
                    overflow: 'hidden',
                    borderRadius: radius.medium,
                  }
                : { position: 'absolute', width: 1, height: 1, opacity: 0 }
            }
            onPhotoLoad={({ nativeEvent }) =>
              setLoaded(nativeEvent.width > 0 && nativeEvent.height > 0 ? source : undefined)
            }
          />
        )}
        <AttachmentLabel
          name={name}
          mime={mime}
          detail={detail}
          compact={compact}
          thumbnailVisible={thumbnailVisible}
        />
      </Action>
      {trailing}
    </View>
  );
}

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

function AttachmentLabel({
  name,
  mime,
  detail,
  compact,
  thumbnailVisible = false,
}: Pick<Props, 'name' | 'mime' | 'detail' | 'compact'> & { thumbnailVisible?: boolean }) {
  const { colors } = useTheme();
  const type = mime.split('/')[0];
  const Icon =
    type === 'image' ? ImageIcon : type === 'video' ? Play : type === 'audio' ? Music2 : FileText;

  return (
    <View
      style={{
        flexDirection: 'row',
        alignItems: 'center',
        gap: space.medium,
        paddingHorizontal: space.medium,
        paddingVertical: space.small,
        flex: compact ? 1 : undefined,
      }}
    >
      {!thumbnailVisible && <Icon color={colors.secondary} size={size.icon} />}
      <View style={{ flex: 1, gap: space.hair }}>
        <Text variant="action" numberOfLines={1} ellipsizeMode="middle">
          {name}
        </Text>
        {(!thumbnailVisible || compact) && (
          <Text variant="detail" tone="secondary" numberOfLines={1}>
            {detail}
          </Text>
        )}
      </View>
    </View>
  );
}
