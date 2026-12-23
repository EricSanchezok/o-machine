// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ChevronLeft from 'lucide-react-native/icons/chevron-left';
import ChevronRight from 'lucide-react-native/icons/chevron-right';
import Copy from 'lucide-react-native/icons/copy';
import Download from 'lucide-react-native/icons/download';
import ExternalLink from 'lucide-react-native/icons/external-link';
import ImageIcon from 'lucide-react-native/icons/image';
import Maximize from 'lucide-react-native/icons/maximize';
import Share from 'lucide-react-native/icons/share';
import { ScrollView, StyleSheet, useWindowDimensions, View } from 'react-native';
import Animated, { FadeInDown } from 'react-native-reanimated';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { native } from '../bridge/client';
import { useCommand } from '../bridge/operations';
import { NativePhoto, type Photo } from '../bridge/photo';
import type { Glyph } from '../design/glyphs';
import { Action } from '../design/primitives/Action';
import { OverlayBackdrop } from '../design/primitives/Overlay';
import { useTheme } from '../design/Theme';
import { motion, radius, size, space } from '../design/tokens';
import { useLanguage } from '../i18n/Language';
import type { StripPhoto } from './photoPages';

export type PhotoAction = {
  label: string;
  testID: string;
  icon: Glyph;
  onPress: () => void;
};

// Limit the strip to nearby, cache-only previews even in a large album.
export function PhotoStrip({
  thumbnails,
  total,
  hasMore,
  loadingMore,
  index,
  move,
}: {
  thumbnails: StripPhoto[];
  total: number;
  hasMore?: boolean;
  loadingMore?: boolean;
  index: number;
  move: (index: number) => void;
}) {
  const { width } = useWindowDimensions();
  const { colors } = useTheme();
  const insets = useSafeAreaInsets();
  const { t } = useLanguage();
  const usable = width - (space.regular + Math.max(insets.left, insets.right)) * 2;
  const count = Math.max(1, Math.min(thumbnails.length, Math.floor(usable / size.action) - 2));
  const offset = index - thumbnails[0].index;
  const first = Math.max(0, Math.min(thumbnails.length - count, offset - Math.floor(count / 2)));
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
      {thumbnails.slice(first, first + count).map(({ index: position, source, key }) => {
        const active = position === index;
        const edge = active ? size.action - space.small : size.miniPhoto;
        return (
          <Action
            key={key}
            iconOnly
            tone="viewer"
            style={{ backgroundColor: undefined, width: size.action }}
            accessibilityState={{ selected: active }}
            label={
              hasMore
                ? t('photoIndex', { index: position + 1 })
                : t('photoPosition', { index: position + 1, total: total })
            }
            onPress={() => move(position)}
          >
            <View
              pointerEvents="none"
              style={{
                width: edge,
                height: edge,
                opacity: active ? 1 : 0.6,
                borderRadius: radius.small,
                overflow: 'hidden',
                backgroundColor: colors.viewerAction,
                alignItems: 'center',
                justifyContent: 'center',
              }}
            >
              {source ? (
                <NativePhoto style={StyleSheet.absoluteFill} source={source} />
              ) : (
                <ImageIcon size={size.smallIcon} color={colors.viewerInk} />
              )}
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
        disabled={index + 1 >= total}
        busy={loadingMore && index + 1 >= total}
        onPress={() => move(index + 1)}
      />
    </View>
  );
}

export function PhotoActions({
  photo,
  loaded,
  loadOriginal,
  menuActions,
  dismiss,
}: {
  photo: Photo;
  loaded: boolean;
  loadOriginal?: () => void;
  menuActions?: readonly PhotoAction[];
  dismiss: () => void;
}) {
  const { t } = useLanguage();
  const { colors, reduceMotion } = useTheme();
  const { run, busy } = useCommand();
  const { generation, kind, id, mime, name } = photo;
  const insets = useSafeAreaInsets();
  function performPhotoAction(action: 'copy' | 'save' | 'share' | 'open') {
    void run(async () => {
      try {
        if (action === 'open') await native.openFile(generation, kind, id, mime, name);
        else await native.exportFile(generation, kind, id, mime, name, action);
      } finally {
        dismiss();
      }
    });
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
        {busy ? (
          <Action busy tone="viewer" label={t('preparingFile')} />
        ) : (
          <ScrollView bounces={false} style={{ flexGrow: 0 }}>
            {loadOriginal && (
              <Action
                tone="viewer"
                icon={Maximize}
                label={t('viewOriginal')}
                testID="photo-original"
                onPress={loadOriginal}
                style={{ justifyContent: 'flex-start', backgroundColor: undefined }}
              />
            )}
            {menuActions?.map((action) => (
              <Action
                key={action.testID}
                {...action}
                tone="viewer"
                style={{ justifyContent: 'flex-start', backgroundColor: undefined }}
              />
            ))}
            {loaded && (
              <>
                <Action
                  label={t('copyPhoto')}
                  tone="viewer"
                  icon={Copy}
                  style={{ justifyContent: 'flex-start', backgroundColor: undefined }}
                  onPress={() => performPhotoAction('copy')}
                />
                <Action
                  label={t('savePhoto')}
                  tone="viewer"
                  icon={Download}
                  style={{ justifyContent: 'flex-start', backgroundColor: undefined }}
                  onPress={() => performPhotoAction('save')}
                />
              </>
            )}
            <Action
              label={t('shareFile')}
              tone="viewer"
              icon={Share}
              style={{ justifyContent: 'flex-start', backgroundColor: undefined }}
              onPress={() => performPhotoAction('share')}
            />
            <Action
              label={t('openIn')}
              tone="viewer"
              icon={ExternalLink}
              style={{ justifyContent: 'flex-start', backgroundColor: undefined }}
              onPress={() => performPhotoAction('open')}
            />
          </ScrollView>
        )}
      </Animated.View>
    </View>
  );
}
