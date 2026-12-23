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
import MessageCircle from 'lucide-react-native/icons/message-circle';
import Paperclip from 'lucide-react-native/icons/paperclip';
import Share from 'lucide-react-native/icons/share';
import { ScrollView, StyleSheet, useWindowDimensions, View } from 'react-native';
import Animated, { FadeInDown } from 'react-native-reanimated';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { native } from '../bridge/client';
import { useCommand } from '../bridge/operations';
import type { Photo } from '../bridge/photo';
import { Action } from '../design/primitives/Action';
import { OverlayBackdrop } from '../design/primitives/Overlay';
import { useTheme } from '../design/Theme';
import { motion, radius, size, space } from '../design/tokens';
import { useLanguage } from '../i18n/Language';
import { PhotoTile } from './PhotoTile';

// Limit the strip to nearby, cache-only previews even in a large album.
export function PhotoStrip({
  photos,
  available,
  index,
  move,
}: {
  photos: Photo[];
  available: readonly number[];
  index: number;
  move: (index: number) => void;
}) {
  const { width } = useWindowDimensions();
  const { colors } = useTheme();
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
        const edge = active ? size.action - space.small : size.miniPhoto;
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
              {available.includes(position) ? (
                <PhotoTile photo={photo} square={edge} />
              ) : (
                <View
                  style={{
                    width: edge,
                    height: edge,
                    borderRadius: radius.small,
                    backgroundColor: colors.viewerAction,
                    alignItems: 'center',
                    justifyContent: 'center',
                  }}
                >
                  <ImageIcon size={size.smallIcon} color={colors.viewerInk} />
                </View>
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
        disabled={index + 1 >= photos.length}
        onPress={() => move(index + 1)}
      />
    </View>
  );
}

export function PhotoActions({
  photo,
  loaded,
  loadOriginal,
  useInChat,
  showInChat,
  dismiss,
}: {
  photo: Photo;
  loaded: boolean;
  loadOriginal?: () => void;
  useInChat?: () => void;
  showInChat?: () => void;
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
            {useInChat && (
              <Action
                tone="viewer"
                icon={Paperclip}
                label={t('useInChat')}
                onPress={useInChat}
                style={{ justifyContent: 'flex-start', backgroundColor: undefined }}
              />
            )}
            {showInChat && (
              <Action
                tone="viewer"
                icon={MessageCircle}
                label={t('showInChat')}
                onPress={showInChat}
                style={{ justifyContent: 'flex-start', backgroundColor: undefined }}
              />
            )}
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
