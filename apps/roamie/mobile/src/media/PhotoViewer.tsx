// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { StatusBar } from 'expo-status-bar';
import Ellipsis from 'lucide-react-native/icons/ellipsis';
import Scan from 'lucide-react-native/icons/scan';
import X from 'lucide-react-native/icons/x';
import { useCallback, useContext, useEffect, useLayoutEffect, useMemo, useState } from 'react';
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
import { NativePhoto, type Photo, type PhotoSession, PhotoSessionContext } from '../bridge/photo';
import { Action } from '../design/primitives/Action';
import { Overlay } from '../design/primitives/Overlay';
import { Text } from '../design/primitives/Text';
import { useTheme } from '../design/Theme';
import { motion, radius, size, space } from '../design/tokens';
import { useLanguage } from '../i18n/Language';
import { type PhotoAction, PhotoActions, PhotoStrip } from './PhotoActions';
import {
  fittedSize,
  type PhotoAnchor,
  type PhotoOrigin,
  thumbnailTransform,
} from './photoGeometry';
import {
  hasSize,
  loadedPage,
  photoPages,
  requestOriginal,
  retryViewer,
  stripThumbnails,
} from './photoPages';
import { usePhotoGestures } from './usePhotoGestures';

// A system picker can background the app and replace its session. Keep the
// selected identity and geometry, never a file handle or a stale generation.
export type SelectedPhoto = { index: number; id: string; origin?: PhotoAnchor };

type Album = {
  photos: Photo[];
  primaryAction?: PhotoAction;
  hasMore?: boolean;
  loadingMore?: boolean;
  menuActions?: readonly PhotoAction[];
  onSelect: (photo: SelectedPhoto) => void;
};

export function PhotoViewer({
  selection,
  dismiss,
  ...album
}: Album & {
  selection: SelectedPhoto;
  dismiss: () => void;
}) {
  const { photos } = album;
  // The window hosts overlays outside the route. Capture the same session
  // snapshot that supplied the photos before handing the page to the host.
  const session = useContext(PhotoSessionContext);
  const { reduceMotion } = useTheme();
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
  return (
    <Overlay dismiss={close}>
      <StatusBar style="light" />
      <PhotoPage
        {...album}
        session={session}
        index={index}
        origin={exit ? exit.target : selection.origin?.initial}
        progress={progress}
        options={options}
        showOptions={() => setOptions(true)}
        close={close}
      />
    </Overlay>
  );
}

function PhotoPage({
  photos,
  session,
  index,
  origin,
  progress,
  options,
  showOptions,
  primaryAction,
  hasMore,
  loadingMore,
  menuActions,
  onSelect,
  close,
}: Album & {
  session?: Pick<PhotoSession, 'generation' | 'pairing'>;
  index: number;
  origin?: PhotoOrigin;
  progress: SharedValue<number>;
  options: boolean;
  showOptions: () => void;
  close: () => void;
}) {
  const [controls, setControls] = useState(true);
  function move(next: number) {
    if (next !== index && photos[next]) onSelect({ index: next, id: photos[next].id });
  }
  const { t } = useLanguage();
  const { colors, reduceMotion } = useTheme();
  const insets = useSafeAreaInsets();
  const { width, height } = useWindowDimensions();
  const [windowPages, setWindowPages] = useState(() => photoPages(photos, index, [], session));
  const pages = useMemo(
    () => photoPages(photos, index, windowPages, session),
    [photos, index, windowPages, session],
  );
  // Commit the new five-page window before handling load events. The render
  // path itself is pure, including when an album grows or a session changes.
  useLayoutEffect(() => {
    if (pages !== windowPages) {
      setWindowPages((current) =>
        current === windowPages ? pages : photoPages(photos, index, current, session),
      );
    }
  }, [pages, windowPages, photos, index, session]);
  const strip = useMemo(() => stripThumbnails(pages), [pages]);
  const activePage = pages[index - pages[0].index];
  const activeViewer = activePage.viewer;
  const photo = photos[index];
  const count = photos.length;
  const { name } = photo;
  const loaded = hasSize(activePage.viewerSize);
  const dimensions = hasSize(activePage.originalSize)
    ? activePage.originalSize
    : loaded
      ? activePage.viewerSize
      : activePage.thumbnailSize;
  function loadOriginal() {
    if (activeViewer) setWindowPages((current) => requestOriginal(current, activeViewer));
  }
  function retry() {
    if (activeViewer) setWindowPages((current) => retryViewer(current, activeViewer));
  }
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
  const failed = !!activePage.viewerSize && !loaded;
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
              const extent = hasSize(page.viewerSize) ? page.viewerSize : page.thumbnailSize;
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
                      source={page.thumbnail}
                      onPhotoLoad={({ nativeEvent }) =>
                        setWindowPages((current) =>
                          loadedPage(current, page.thumbnail, nativeEvent),
                        )
                      }
                    />
                    {viewer && (
                      <NativePhoto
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
                    {active && !hasSize(extent) && !page.viewerSize && (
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
          {failed && !hasSize(activePage.thumbnailSize) && (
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
              <Action label={t('retry')} tone="viewer" testID="photo-retry" onPress={retry} />
            )}
            {activePage.original && !hasSize(activePage.originalSize) && (
              <Action
                testID="photo-original-status"
                tone="viewer"
                busy={!activePage.originalSize}
                label={t(activePage.originalSize ? 'retryOriginal' : 'loadingOriginal')}
                onPress={loadOriginal}
              />
            )}
            {(count > 1 || hasMore) && (
              <PhotoStrip
                thumbnails={strip}
                total={count}
                hasMore={hasMore}
                loadingMore={loadingMore}
                index={index}
                move={move}
              />
            )}
            {primaryAction && (
              <Action
                {...primaryAction}
                tone="viewer"
                style={{ width: '100%', maxWidth: size.column }}
              />
            )}
          </Animated.View>
        </Animated.View>
      )}
      {options && (
        <Overlay dismiss={close}>
          <PhotoActions
            menuActions={menuActions}
            photo={photo}
            loadOriginal={
              loaded && !activePage.original && photo.kind === 'blob'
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
