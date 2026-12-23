// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { StatusBar } from 'expo-status-bar';
import Ellipsis from 'lucide-react-native/icons/ellipsis';
import Reply from 'lucide-react-native/icons/reply';
import Scan from 'lucide-react-native/icons/scan';
import X from 'lucide-react-native/icons/x';
import { useCallback, useEffect, useState } from 'react';
import { ActivityIndicator, Platform, StyleSheet, useWindowDimensions, View } from 'react-native';
import { GestureDetector } from 'react-native-gesture-handler';
import Animated, {
  Easing,
  FadeIn,
  FadeOut,
  type SharedValue,
  useSharedValue,
  withTiming,
} from 'react-native-reanimated';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { scheduleOnRN } from 'react-native-worklets';
import { NativePhoto, type Photo } from '../bridge/photo';
import { Action } from '../design/primitives/Action';
import { Overlay } from '../design/primitives/Overlay';
import { Text } from '../design/primitives/Text';
import { useTheme } from '../design/Theme';
import { motion, radius, size, space } from '../design/tokens';
import { useLanguage } from '../i18n/Language';
import { PhotoActions, PhotoStrip } from './PhotoActions';
import {
  fittedSize,
  type PhotoAnchor,
  type PhotoOrigin,
  thumbnailTransform,
} from './photoGeometry';
import { hasSize, loadedPage, photoPages, requestOriginal } from './photoPages';
import { usePhotoGestures } from './usePhotoGestures';

// A system picker can background the app and replace its session. Keep the
// selected identity and geometry, never a file handle or a stale generation.
export type SelectedPhoto = { index: number; id: string; origin?: PhotoAnchor };

export function PhotoViewer({
  photos,
  selection,
  reply,
  useInChat,
  showInChat,
  onSelect,
  dismiss,
}: {
  photos: Photo[];
  selection: SelectedPhoto;
  reply?: () => void;
  useInChat?: () => void;
  showInChat?: () => void;
  onSelect: (photo: SelectedPhoto) => void;
  dismiss: () => void;
}) {
  const { reduceMotion } = useTheme();
  const [controls, setControls] = useState(true);
  const [options, setOptions] = useState(false);
  const [exit, setExit] = useState<{ target?: PhotoOrigin; finish: () => void }>();
  const progress = useSharedValue(reduceMotion ? 1 : 0);
  const index =
    photos[selection.index]?.id === selection.id
      ? selection.index
      : photos.findIndex((item) => item.id === selection.id);
  const photo = photos[index];
  useEffect(() => {
    if (!photo) dismiss();
  }, [photo, dismiss]);
  useEffect(() => {
    const finish = exit?.finish;
    progress.value = withTiming(
      exit ? 0 : 1,
      {
        duration: reduceMotion ? 0 : exit ? motion.reveal : motion.settle,
        easing: Easing.out(Easing.cubic),
      },
      (finished) => {
        if (finished && finish) scheduleOnRN(finish);
      },
    );
  }, [progress, reduceMotion, exit]);
  const close = useCallback(() => {
    if (options) return setOptions(false);
    if (reduceMotion) return dismiss();
    // Dismissing the keyboard, a new message, or a rotation can all move the
    // source. Resolve it at release and fade if its row was recycled.
    if (!exit) setExit({ target: selection.origin?.measure(), finish: dismiss });
  }, [options, reduceMotion, exit, selection.origin, dismiss]);
  if (!photo) return null;
  const page = (
    <PhotoPage
      photos={photos}
      index={index}
      origin={exit ? exit.target : selection.origin?.initial}
      progress={progress}
      controls={controls}
      setControls={setControls}
      options={options}
      showOptions={() => setOptions(true)}
      useInChat={useInChat}
      showInChat={showInChat}
      reply={
        reply &&
        (() => {
          dismiss();
          reply();
        })
      }
      move={(next) => {
        if (next !== index && photos[next]) onSelect({ index: next, id: photos[next].id });
      }}
      close={close}
    />
  );
  return (
    <Overlay dismiss={close}>
      <StatusBar style="light" />
      {page}
    </Overlay>
  );
}

function PhotoPage({
  photos,
  index,
  origin,
  progress,
  controls,
  setControls,
  options,
  showOptions,
  reply,
  useInChat,
  showInChat,
  move,
  close,
}: {
  photos: Photo[];
  index: number;
  origin?: PhotoOrigin;
  progress: SharedValue<number>;
  controls: boolean;
  setControls: (visible: boolean) => void;
  options: boolean;
  showOptions: () => void;
  reply?: () => void;
  useInChat?: () => void;
  showInChat?: () => void;
  move: (index: number) => void;
  close: () => void;
}) {
  const { t } = useLanguage();
  const { colors, reduceMotion } = useTheme();
  const insets = useSafeAreaInsets();
  const { width, height } = useWindowDimensions();
  const [windowPages, setWindowPages] = useState(() => photoPages(photos, index));
  const pages = photoPages(photos, index, windowPages);
  if (pages !== windowPages) setWindowPages(pages);
  const selection = pages[index - pages[0].index];
  const photo = photos[index];
  const count = photos.length;
  const { name } = photo;
  const loaded = hasSize(selection.image);
  const dimensions = hasSize(selection.originalSize)
    ? selection.originalSize
    : loaded
      ? selection.image
      : selection.preview;
  const loadOriginal = () => setWindowPages((current) => requestOriginal(current, index, photo));
  const frame = { width, height };
  const inset = space.regular + Math.max(insets.left, insets.right);
  const stage = {
    width: Math.max(1, width - 2 * inset),
    height: Math.max(1, height - 2 * space.regular),
  };
  const fitted = fittedSize(hasSize(dimensions) ? dimensions : (origin ?? stage), stage);
  const thumbnail = thumbnailTransform(origin, fitted, frame);
  function restingOffset(imageHeight: number) {
    return height > width && imageHeight < height - size.bar * 4 ? -size.bar / 2 : 0;
  }
  const restingY = restingOffset(fitted.height);
  const previous = index > 0 ? () => move(index - 1) : undefined;
  const next = index + 1 < count ? () => move(index + 1) : undefined;
  const gestures = usePhotoGestures(
    { index, photo: fitted, frame, ready: loaded, restingY, thumbnail, progress, reduceMotion },
    { previous, next, dismiss: close, toggleControls: () => setControls(!controls), setControls },
  );
  const failed = !!selection.image && !loaded;
  // Dragging controls the whole overlay. Fade the two button rows separately
  // so their entrance never overrides the gesture's opacity during a pull.
  const buttonFade = reduceMotion
    ? undefined
    : { entering: FadeIn.duration(motion.fade), exiting: FadeOut.duration(motion.fade) };
  return (
    <View style={{ flex: 1 }} accessibilityViewIsModal onAccessibilityEscape={close}>
      <Animated.View
        style={[StyleSheet.absoluteFill, { backgroundColor: colors.viewer }, gestures.backdrop]}
      />
      <GestureDetector gesture={gestures.gesture}>
        <View
          collapsable={false}
          style={{ flex: 1, justifyContent: 'center', alignItems: 'center' }}
          accessible={Platform.OS === 'ios' || !controls}
          importantForAccessibility="yes"
          onFocus={() => setControls(true)}
          accessibilityRole="image"
          accessibilityLabel={name}
          testID="photo-viewer"
          onAccessibilityTap={() => setControls(true)}
        >
          <Animated.View
            style={[
              {
                width: stage.width,
                height: stage.height,
                alignItems: 'center',
                justifyContent: 'center',
              },
              gestures.pages,
            ]}
            pointerEvents="none"
          >
            {pages.map((page) => {
              const active = page.index === index;
              const extent = hasSize(page.image) ? page.image : page.preview;
              const bounds = active ? fitted : fittedSize(hasSize(extent) ? extent : stage, stage);
              const viewer = page.viewer;
              return (
                <View
                  key={page.key}
                  style={[
                    StyleSheet.absoluteFill,
                    {
                      alignItems: 'center',
                      justifyContent: 'center',
                      transform: [{ translateX: page.index * width }],
                    },
                  ]}
                >
                  <Animated.View
                    style={[
                      { ...bounds, overflow: 'hidden', borderRadius: radius.small },
                      active
                        ? gestures.image
                        : { transform: [{ translateY: restingOffset(bounds.height) }] },
                    ]}
                  >
                    <NativePhoto
                      style={StyleSheet.absoluteFill}
                      source={page.gallery}
                      onPhotoLoad={({ nativeEvent }) =>
                        setWindowPages((current) => loadedPage(current, page.gallery, nativeEvent))
                      }
                    />
                    {viewer && (
                      <NativePhoto
                        key={page.attempt}
                        style={StyleSheet.absoluteFill}
                        source={viewer}
                        onPhotoLoad={({ nativeEvent }) =>
                          setWindowPages((current) => loadedPage(current, viewer, nativeEvent))
                        }
                      />
                    )}
                    {active &&
                      page.original &&
                      (!page.originalSize || hasSize(page.originalSize)) && (
                        <NativePhoto
                          style={StyleSheet.absoluteFill}
                          source={page.original}
                          onPhotoLoad={({ nativeEvent }) => {
                            const source = page.original;
                            if (source)
                              setWindowPages((current) => loadedPage(current, source, nativeEvent));
                          }}
                        />
                      )}
                    {active && !hasSize(extent) && !page.image && (
                      <ActivityIndicator style={StyleSheet.absoluteFill} color={colors.viewerInk} />
                    )}
                  </Animated.View>
                </View>
              );
            })}
          </Animated.View>
        </View>
      </GestureDetector>
      {(controls || failed) && (
        <Animated.View
          style={[
            StyleSheet.absoluteFill,
            gestures.chrome,
            {
              paddingTop: insets.top + space.small,
              paddingBottom: insets.bottom + space.small,
              paddingHorizontal: inset,
              justifyContent: 'space-between',
            },
          ]}
          pointerEvents="box-none"
        >
          <Animated.View
            {...buttonFade}
            pointerEvents="box-none"
            style={{ flexDirection: 'row', alignItems: 'center', justifyContent: 'space-between' }}
          >
            <Action
              label={t('close')}
              icon={X}
              iconOnly
              tone="viewer"
              onPress={close}
              testID="close-photo"
            />
            {loaded && (
              <Action
                label={t('zoomPhoto')}
                icon={Scan}
                iconOnly
                tone="viewer"
                onPress={gestures.zoom}
                testID="zoom-photo"
              />
            )}
            <Action
              label={t('more')}
              icon={Ellipsis}
              iconOnly
              tone="viewer"
              onPress={showOptions}
              testID="photo-options"
            />
          </Animated.View>
          {failed && !hasSize(selection.preview) && (
            <Text tone="viewerInk" style={{ textAlign: 'center' }}>
              {t('photoUnavailable')}
            </Text>
          )}
          <Animated.View
            {...buttonFade}
            pointerEvents="box-none"
            style={{ alignItems: 'center', gap: space.small }}
          >
            {failed && (
              <Action
                label={t('retry')}
                tone="viewer"
                onPress={() => {
                  setWindowPages((current) =>
                    current.map((page) =>
                      page === selection ? { ...page, viewer: undefined, image: undefined } : page,
                    ),
                  );
                }}
              />
            )}
            {selection.original && !hasSize(selection.originalSize) && (
              <Action
                testID="photo-original-status"
                tone="viewer"
                busy={!selection.originalSize}
                label={t(selection.originalSize ? 'retryOriginal' : 'loadingOriginal')}
                onPress={loadOriginal}
              />
            )}
            {count > 1 && (
              <PhotoStrip
                photos={photos}
                available={pages
                  .filter((page) => hasSize(page.preview) || hasSize(page.image))
                  .map((page) => page.index)}
                index={index}
                move={move}
              />
            )}
            {reply && (
              <Action
                label={t('replyToPhoto')}
                icon={Reply}
                tone="viewer"
                testID="reply-to-photo"
                style={{ width: '100%', maxWidth: size.column }}
                onPress={reply}
              />
            )}
          </Animated.View>
        </Animated.View>
      )}
      {options && (
        <Overlay dismiss={close}>
          <PhotoActions
            useInChat={useInChat}
            showInChat={showInChat}
            photo={photo}
            loadOriginal={
              loaded && !selection.original && photo.kind === 'blob'
                ? () => {
                    close();
                    loadOriginal();
                  }
                : undefined
            }
            loaded={loaded}
            dismiss={close}
          />
        </Overlay>
      )}
    </View>
  );
}
