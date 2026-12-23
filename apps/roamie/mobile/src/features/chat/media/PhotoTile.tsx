// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ImageIcon from 'lucide-react-native/icons/image';
import ZoomIn from 'lucide-react-native/icons/zoom-in';
import { useMemo, useRef, useState } from 'react';
import { ActivityIndicator, Dimensions, StyleSheet, View } from 'react-native';
import Animated, { useAnimatedStyle, withTiming } from 'react-native-reanimated';
import { NativePhoto, type Photo, type PhotoSource } from '../../../bridge/photo';
import { Action, type ActionAlternatives } from '../../../design/primitives/Action';
import { Text } from '../../../design/primitives/Text';
import { useTheme } from '../../../design/Theme';
import { motion, radius, size, space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import type { PhotoAnchor, PhotoOrigin } from './photoGeometry';

export function PhotoTile({
  photo,
  allowDownload = false,
  square,
  open,
  alternatives,
  highlighted,
  lifted,
}: {
  photo: Photo;
  allowDownload?: boolean;
  square?: number;
  open?: (origin?: PhotoAnchor) => void;
  alternatives?: ActionAlternatives;
  highlighted?: boolean;
  lifted?: boolean;
}) {
  const { colors, reduceMotion } = useTheme();
  const { t } = useLanguage();
  const { name, generation, kind, id } = photo;
  const tileRef = useRef<View>(null);
  const [preview, setPreview] = useState<{ ratio: number; automatic: boolean }>();
  const ratio = preview?.ratio;
  // A cached thumbnail is already on screen. Becoming viewable must not
  // clear and decode it a second time.
  const automatic = allowDownload && (!ratio || preview.automatic);
  const source = useMemo<PhotoSource>(() => {
    const identity = { generation, kind, id };
    return automatic ? { ...identity, purpose: 'timeline' } : identity;
  }, [generation, kind, id, automatic]);
  const loading = automatic && !preview?.automatic;
  const unavailable = automatic && preview?.automatic && ratio === 0;
  const [focused, setFocused] = useState(false);
  const shape = square ? 1 : Math.max(0.62, Math.min(2.4, ratio || 1.55));
  const width = square ?? Math.min(size.picture, size.attachmentPreview * shape);
  // Fade only the exact lifted tile. The layout and the loaded thumbnail
  // stay in the list, ready for the last frame of a pull to dismiss.
  const sourceVisibility = useAnimatedStyle(() => ({
    opacity: lifted ? withTiming(0, { duration: reduceMotion ? 0 : motion.press }) : 1,
  }));
  function measure(): PhotoOrigin | undefined {
    const node = tileRef.current;
    if (!node?.isConnected) return;
    const { left, top, width, height } = node.getBoundingClientRect();
    const viewport = Dimensions.get('window');
    return {
      left,
      top,
      width,
      height,
      viewport: { width: viewport.width, height: viewport.height },
    };
  }
  const tile = (
    <Animated.View
      ref={tileRef}
      collapsable={false}
      pointerEvents="none"
      style={[
        {
          width,
          maxWidth: '100%',
          aspectRatio: shape,
          overflow: 'hidden',
          borderRadius: width < size.action ? radius.small : radius.medium,
          backgroundColor: colors.raised,
          alignItems: 'center',
          justifyContent: 'center',
          gap: space.tiny,
        },
        sourceVisibility,
      ]}
    >
      {loading ? (
        <ActivityIndicator color={colors.secondary} />
      ) : (
        ratio === 0 && (
          <>
            <ImageIcon size={size.icon} color={colors.secondary} />
            {width >= size.action && (
              <Text tone="secondary" variant="caption" numberOfLines={1}>
                {t(unavailable ? 'previewUnavailable' : 'fileImage')}
              </Text>
            )}
          </>
        )
      )}
      <NativePhoto
        style={StyleSheet.absoluteFill}
        source={source}
        onPhotoLoad={({ nativeEvent }) => {
          const { width, height } = nativeEvent;
          setPreview({ ratio: height > 0 ? width / height : 0, automatic });
        }}
      />
      {(highlighted || focused) && (
        <View
          style={[
            StyleSheet.absoluteFill,
            { backgroundColor: colors.scrim, alignItems: 'center', justifyContent: 'center' },
          ]}
        >
          {focused && (
            <View
              style={{
                borderRadius: radius.round,
                padding: space.small,
                backgroundColor: colors.viewerAction,
              }}
            >
              <ZoomIn size={size.smallIcon} color={colors.viewerInk} />
            </View>
          )}
        </View>
      )}
    </Animated.View>
  );
  return open ? (
    <Action
      {...alternatives}
      testID={ratio ? 'photo-preview' : loading ? 'photo-loading' : 'photo-placeholder'}
      label={t('openFile', { name })}
      accessibilityHint={unavailable ? t('previewUnavailable') : undefined}
      onFocus={() => setFocused(true)}
      onBlur={() => setFocused(false)}
      onPress={() => {
        const initial = ratio ? measure() : undefined;
        open(initial && { initial, measure });
      }}
      style={{ borderRadius: radius.medium, maxWidth: '100%' }}
    >
      {tile}
    </Action>
  ) : (
    tile
  );
}
