// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ChevronLeft from 'lucide-react-native/icons/chevron-left';
import ChevronRight from 'lucide-react-native/icons/chevron-right';
import Copy from 'lucide-react-native/icons/copy';
import Download from 'lucide-react-native/icons/download';
import ExternalLink from 'lucide-react-native/icons/external-link';
import { ScrollView, StyleSheet, useWindowDimensions, View } from 'react-native';
import Animated, { FadeInDown } from 'react-native-reanimated';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { native } from '../../../bridge/client';
import { useCommand } from '../../../bridge/operations';
import type { Photo } from '../../../bridge/photo';
import { Action } from '../../../design/primitives/Action';
import { OverlayBackdrop } from '../../../design/primitives/Overlay';
import { useTheme } from '../../../design/Theme';
import { motion, radius, size, space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import { PhotoTile } from './PhotoTile';

// Limit the strip to nearby, cache-only previews even in a large album.
export function PhotoStrip({
  photos,
  index,
  move,
}: {
  photos: Photo[];
  index: number;
  move: (index: number) => void;
}) {
  const { width } = useWindowDimensions();
  const insets = useSafeAreaInsets();
  const { t } = useLanguage();
  const usable = width - (space.regular + Math.max(insets.left, insets.right)) * 2;
  const count = Math.max(1, Math.min(5, Math.floor(usable / size.action) - 2));
  const first = Math.max(0, Math.min(photos.length - count, index - Math.floor(count / 2)));
  return (
    <View style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'center' }}>
      <Action
        label={t('previousPhoto')}
        icon={ChevronLeft}
        iconOnly
        insetIcon
        tone="viewer"
        disabled={index === 0}
        onPress={() => move(index - 1)}
      />
      {photos.slice(first, first + count).map((photo, offset) => {
        const position = first + offset;
        const active = position === index;
        return (
          <Action
            key={`${position}/${photo.id}`}
            iconOnly
            tone="viewer"
            style={{ backgroundColor: undefined, width: size.action }}
            accessibilityState={{ selected: active }}
            label={t('photoPosition', { index: position + 1, total: photos.length })}
            onPress={() => move(position)}
          >
            <View style={{ opacity: active ? 1 : 0.6 }}>
              <PhotoTile
                photo={photo}
                square={active ? size.action - space.small : size.miniPhoto}
              />
            </View>
          </Action>
        );
      })}
      <Action
        label={t('nextPhoto')}
        icon={ChevronRight}
        iconOnly
        insetIcon
        tone="viewer"
        disabled={index + 1 >= photos.length}
        onPress={() => move(index + 1)}
      />
    </View>
  );
}

export function PhotoActions({
  photo,
  loaded,
  dismiss,
}: {
  photo: Photo;
  loaded: boolean;
  dismiss: () => void;
}) {
  const { t } = useLanguage();
  const { colors, reduceMotion } = useTheme();
  const { run, busy } = useCommand();
  const { generation, kind, id, mime, name } = photo;
  const insets = useSafeAreaInsets();
  function performPhotoAction(action: 'copy' | 'save' | 'open') {
    dismiss();
    void run(() =>
      action === 'open'
        ? native.openFile(generation, kind, id, mime, name)
        : native.exportPhoto(generation, kind, id, mime, name, action),
    );
  }
  return (
    <View
      style={[
        StyleSheet.absoluteFill,
        {
          alignItems: 'flex-end',
          paddingTop: insets.top + size.action + space.regular,
          paddingBottom: insets.bottom + space.small,
          paddingHorizontal: Math.max(insets.left, insets.right) + space.regular,
        },
      ]}
      accessibilityViewIsModal
      onAccessibilityEscape={dismiss}
    >
      <OverlayBackdrop dismiss={dismiss} />
      <Animated.View
        entering={reduceMotion ? undefined : FadeInDown.duration(motion.fade)}
        style={{
          width: size.menu,
          maxWidth: '100%',
          maxHeight: '100%',
          backgroundColor: colors.viewerAction,
          borderRadius: radius.bubble,
          paddingVertical: space.tiny,
        }}
      >
        <ScrollView bounces={false} style={{ flexGrow: 0 }}>
          {loaded && (
            <>
              <Action
                label={t('copyPhoto')}
                tone="viewer"
                icon={Copy}
                disabled={busy}
                style={{ justifyContent: 'flex-start', backgroundColor: undefined }}
                onPress={() => performPhotoAction('copy')}
              />
              <Action
                label={t('savePhoto')}
                tone="viewer"
                icon={Download}
                disabled={busy}
                style={{ justifyContent: 'flex-start', backgroundColor: undefined }}
                onPress={() => performPhotoAction('save')}
              />
            </>
          )}
          <Action
            label={t('openIn')}
            tone="viewer"
            icon={ExternalLink}
            disabled={busy}
            style={{ justifyContent: 'flex-start', backgroundColor: undefined }}
            onPress={() => performPhotoAction('open')}
          />
        </ScrollView>
      </Animated.View>
    </View>
  );
}
