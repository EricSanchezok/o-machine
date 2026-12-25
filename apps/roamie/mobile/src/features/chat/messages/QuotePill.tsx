// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import X from 'lucide-react-native/icons/x';
import { useMemo, useState } from 'react';
import { View } from 'react-native';
import { NativePhoto } from '../../../bridge/photo';
import { Action } from '../../../design/primitives/Action';
import { Text } from '../../../design/primitives/Text';
import { useTheme } from '../../../design/Theme';
import { radius, size, space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import { cachedThumbnail } from '../../../media/photoPreview';
import type { QuotePreview } from '../timeline/messageText';

function QuotePhoto({ generation, id }: { generation: string; id: string }) {
  const source = useMemo(() => cachedThumbnail({ generation, id, kind: 'blob' }), [generation, id]);
  const [missing, setMissing] = useState(false);
  if (missing) return null;
  return (
    <NativePhoto
      source={source}
      pointerEvents="none"
      onPhotoLoad={({ nativeEvent }) => setMissing(!nativeEvent.width)}
      style={{
        width: size.miniPhoto,
        height: size.miniPhoto,
        borderRadius: radius.small,
        overflow: 'hidden',
      }}
    />
  );
}

export function QuotePill({
  quote,
  generation,
  locate,
  remove,
  disabled,
}: {
  quote: QuotePreview;
  generation: string;
  locate?: () => void;
  remove?: () => void;
  disabled?: boolean;
}) {
  const { colors } = useTheme();
  const { t } = useLanguage();
  const { text, photoId } = quote;
  const preview = (
    <View
      style={{
        flexDirection: 'row',
        alignItems: 'center',
        gap: space.small,
        maxWidth: '100%',
        paddingLeft: photoId ? space.tiny : space.medium,
        paddingRight: space.medium,
        paddingVertical: space.tiny,
        borderRadius: radius.round,
        borderWidth: remove ? 0 : 1,
        borderColor: colors.divider,
      }}
    >
      {photoId && (
        <QuotePhoto key={`${generation}/${photoId}`} generation={generation} id={photoId} />
      )}
      <Text style={{ flexShrink: 1 }} numberOfLines={1} variant="quote" tone="secondary">
        {text}
      </Text>
    </View>
  );
  return (
    <View
      style={{
        maxWidth: remove ? '100%' : '82%',
        flexDirection: 'row',
        alignItems: 'center',
        borderRadius: radius.round,
        borderWidth: remove ? 1 : 0,
        borderColor: colors.divider,
      }}
    >
      {locate ? (
        <Action
          label={t('jumpToQuote', { message: text })}
          testID={remove ? 'locate-draft-quote' : 'locate-quote'}
          onPress={locate}
          style={{
            alignItems: remove ? 'center' : 'flex-end',
            flexShrink: 1,
            flexGrow: remove ? 1 : 0,
            justifyContent: 'flex-start',
          }}
        >
          {preview}
        </Action>
      ) : (
        preview
      )}
      {remove && (
        <Action
          icon={X}
          iconOnly
          insetIcon
          label={t('cancelReply')}
          testID="cancel-reply"
          disabled={disabled}
          onPress={remove}
        />
      )}
    </View>
  );
}
