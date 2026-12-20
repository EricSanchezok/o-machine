// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { FileText, Image as ImageIcon, Music2, Play } from 'lucide-react-native';
import { type ReactNode, useMemo, useState } from 'react';
import { View } from 'react-native';
import { native } from '../../bridge/client';
import { useCommand } from '../../bridge/operations';
import { type PhotoSource, PhotoThumbnail } from '../../bridge/photo';
import { Action } from '../../design/primitives/Action';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { radius, size, space } from '../../design/tokens';

type Props = PhotoSource & {
  name: string;
  mime: string;
  detail: string;
  compact?: boolean;
  trailing?: ReactNode;
};

export function Attachment({ generation, kind, id, name, mime, detail, compact, trailing }: Props) {
  const { colors } = useTheme();
  const { run, busy } = useCommand();
  const source = useMemo(() => ({ generation, kind, id }), [generation, kind, id]);
  const [loaded, setLoaded] = useState<PhotoSource>();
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
          <PhotoThumbnail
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
            onThumbnail={({ nativeEvent }) =>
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

export function AttachmentLabel({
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
