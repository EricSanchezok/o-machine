// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ImageIcon from 'lucide-react-native/icons/image';
import ZoomIn from 'lucide-react-native/icons/zoom-in';
import { useContext, useEffect, useLayoutEffect, useRef, useState } from 'react';
import { ActivityIndicator, Dimensions, StyleSheet, View } from 'react-native';
import Animated, { useAnimatedStyle, withTiming } from 'react-native-reanimated';
import {
  NativePhoto,
  type Photo,
  PhotoSessionContext,
  type ThumbnailPolicy,
} from '../bridge/photo';
import { Action, type ActionAlternatives } from '../design/primitives/Action';
import { PageCovered, RouteActive } from '../design/primitives/Overlay';
import { Text } from '../design/primitives/Text';
import { useTheme } from '../design/Theme';
import { motion, radius, size, space } from '../design/tokens';
import { useLanguage } from '../i18n/Language';
import type { PhotoAnchor, PhotoOrigin } from './photoGeometry';
import { bindPreview, loadedPreview, schedulePhotoDownload } from './photoPreview';

export function PhotoTile({
  photo,
  inViewport = false,
  thumbnailPolicy = 'allowOriginal',
  square,
  open,
  onHold,
  disabled,
  label,
  alternatives,
  highlighted,
  lifted,
}: {
  photo: Photo;
  inViewport?: boolean;
  thumbnailPolicy?: Exclude<ThumbnailPolicy, 'cacheOnly'>;
  square?: number;
  open?: (origin?: PhotoAnchor) => void;
  alternatives?: ActionAlternatives;
  onHold?: () => void;
  disabled?: boolean;
  label?: string;
  highlighted?: boolean;
  lifted?: boolean;
}) {
  const { colors, reduceMotion } = useTheme();
  const { t } = useLanguage();
  const { name } = photo;
  const tileRef = useRef<View>(null);
  const active = useContext(RouteActive);
  const covered = useContext(PageCovered);
  const session = useContext(PhotoSessionContext);
  const eligible =
    session?.allowAutomatic === true &&
    photo.generation === session.generation &&
    inViewport &&
    active &&
    !covered &&
    photo.kind === 'blob';
  const [preview, setPreview] = useState(() => bindPreview(photo, eligible));
  const binding = bindPreview(photo, eligible, preview);
  useLayoutEffect(() => {
    if (binding !== preview) setPreview(binding);
  }, [binding, preview]);
  const { source, ratio } = binding;
  const automatic = source.thumbnailPolicy === thumbnailPolicy;
  const needsDownload = eligible && !automatic && !ratio;
  useEffect(() => {
    if (needsDownload) return schedulePhotoDownload(source, setPreview, thumbnailPolicy);
  }, [needsDownload, source, thumbnailPolicy]);
  const loading = automatic && ratio === undefined;
  const unavailable = automatic && ratio === 0;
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
        onPhotoLoad={({ nativeEvent }) =>
          setPreview((current) => loadedPreview(current, nativeEvent))
        }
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
      disabled={disabled}
      testID={ratio ? 'photo-preview' : loading ? 'photo-loading' : 'photo-placeholder'}
      label={label ?? t('openFile', { name })}
      onLongPress={onHold}
      delayLongPress={motion.hold}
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
