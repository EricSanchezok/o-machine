// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Download from 'lucide-react-native/icons/download';
import MessageCircle from 'lucide-react-native/icons/message-circle';
import Paperclip from 'lucide-react-native/icons/paperclip';
import Search from 'lucide-react-native/icons/search';
import Share from 'lucide-react-native/icons/share';
import X from 'lucide-react-native/icons/x';
import { useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react';
import {
  ActivityIndicator,
  FlatList,
  Keyboard,
  ScrollView,
  useWindowDimensions,
  View,
  type ViewToken,
} from 'react-native';
import { native } from '../../bridge/client';
import { useCommand } from '../../bridge/operations';
import { blobPhoto } from '../../bridge/photo';
import type { ActiveHome, AttachmentCategory, LibraryItem } from '../../bridge/types';
import { Action, Row } from '../../design/primitives/Action';
import { Field } from '../../design/primitives/Field';
import { useKeyboardLayout } from '../../design/primitives/keyboard';
import { EmptyState, Page } from '../../design/primitives/Page';
import { Sheet } from '../../design/primitives/Sheet';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { floatingSurface, motion, radius, size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { fileTypeLabel } from '../../i18n/locale';
import { PhotoTile } from '../../media/PhotoTile';
import type { SelectedPhoto } from '../../media/PhotoViewer';
import { LibraryFile } from './LibraryFile';
import { LibraryGallery } from './LibraryGallery';
import { columnsFor, entryKey, fileCaption, filters } from './library';
import { useLibrary } from './useLibrary';

type Props = {
  home: ActiveHome;
  back: () => void;
  picking: boolean;
  allowPhotoDownloads: boolean;
  showMessage: (eventId: string) => void;
  attach: (item: LibraryItem) => void;
};

export function LibraryScreen(props: Props) {
  const { t } = useLanguage();
  const { colors } = useTheme();
  const { constrained } = useKeyboardLayout();
  const { run, busy } = useCommand();
  const [category, setCategory] = useState<AttachmentCategory | null>(null);
  const [text, setText] = useState('');
  const field = (
    <View
      style={[
        floatingSurface(colors),
        {
          flexDirection: 'row',
          borderRadius: radius.round,
          alignItems: 'center',
          paddingLeft: space.regular,
          paddingRight: space.tiny,
          gap: space.small,
        },
      ]}
    >
      <Search color={colors.secondary} size={size.icon} />
      <Field
        embedded
        label={t('librarySearch')}
        testID="library-search"
        autoCorrect={false}
        autoCapitalize="none"
        maxLength={256}
        placeholder={t('searchFilesByText')}
        returnKeyType="search"
        value={text}
        onChangeText={setText}
        style={{ flex: 1 }}
      />
      {!!text && (
        <Action
          icon={X}
          label={t('clearSearchText')}
          iconOnly
          insetIcon
          onPress={() => setText('')}
        />
      )}
    </View>
  );
  return (
    <Page
      scroll={false}
      title={t('library')}
      back={props.back}
      footer={field}
      action={
        busy ? (
          <ActivityIndicator
            testID="library-transfer"
            accessible
            accessibilityRole="progressbar"
            accessibilityLabel={t('preparingFile')}
            accessibilityLiveRegion="polite"
            color={colors.secondary}
            style={{ width: size.action }}
          />
        ) : undefined
      }
    >
      {!constrained && (
        <View>
          <ScrollView
            horizontal
            keyboardShouldPersistTaps="handled"
            showsHorizontalScrollIndicator={false}
            contentContainerStyle={{
              gap: space.tiny,
              paddingHorizontal: space.regular,
              paddingVertical: space.small,
            }}
          >
            {filters.map(([value, label]) => (
              <Action
                key={label}
                label={t(label)}
                testID={label}
                accessibilityState={{ selected: value === category }}
                onPress={() => setCategory(value)}
                style={{ paddingHorizontal: space.medium, paddingVertical: space.small }}
              >
                <View style={{ alignItems: 'center', gap: space.tiny }}>
                  <Text variant="action" tone={value === category ? 'ink' : 'secondary'}>
                    {t(label)}
                  </Text>
                  <View
                    style={{
                      height: space.hair,
                      width: size.smallIcon,
                      borderRadius: radius.round,
                      backgroundColor: colors.ink,
                      opacity: value === category ? 1 : 0,
                    }}
                  />
                </View>
              </Action>
            ))}
          </ScrollView>
        </View>
      )}
      <LibraryResults busy={busy} run={run} {...props} category={category} text={text} />
    </Page>
  );
}

function LibraryResults({
  home,
  allowPhotoDownloads,
  showMessage,
  attach,
  picking,
  category,
  text,
  run,
  busy,
}: Props &
  Pick<ReturnType<typeof useCommand>, 'run' | 'busy'> & {
    category: AttachmentCategory | null;
    text: string;
  }) {
  const { generation, history } = home.session;
  const { control } = home.machine;
  const { t } = useLanguage();
  const { colors } = useTheme();
  const { fontScale } = useWindowDimensions();
  const [width, setWidth] = useState(0);
  const [menu, setMenu] = useState<LibraryItem>();
  const [selection, setSelection] = useState<SelectedPhoto>();
  const [visible, setVisible] = useState<ReadonlySet<string>>(new Set());
  const [search, setSearch] = useState('');
  useEffect(() => {
    if (menu || selection) return;
    if (!text.trim()) {
      setSearch('');
      return;
    }
    const timeout = setTimeout(() => setSearch(text.trim()), 200);
    return () => clearTimeout(timeout);
  }, [text, menu, selection]);
  const results = useLibrary({
    generation,
    category,
    search,
    current: history.synchronization === 'current',
  });
  const { items, loading, failed, refreshing, replacing, filter, album } = results;
  const list = useRef<FlatList<LibraryItem>>(null);
  const displayed = useRef(filter);
  useLayoutEffect(() => {
    const previous = displayed.current;
    displayed.current = filter;
    if (previous.category !== filter.category || previous.search !== filter.search) {
      list.current?.scrollToOffset({ offset: 0, animated: false });
    }
  }, [filter]);
  const photoIndex = useMemo(
    () => new Map(album.items.map((item, index) => [entryKey(item), index])),
    [album.items],
  );
  const columns = columnsFor(filter.category, width, fontScale);
  const grid = columns > 1;
  const gap = filter.category === 'photo' ? space.snug : space.medium;
  const inset = space.regular;
  const edge = Math.floor((width - 2 * inset - (columns - 1) * gap) / columns);
  const onVisible = useCallback(
    ({ viewableItems }: { viewableItems: ViewToken<LibraryItem>[] }) => {
      setVisible(new Set(viewableItems.map(({ item }) => entryKey(item))));
    },
    [],
  );
  const canAttach = control && !busy;
  function open(item: LibraryItem) {
    Keyboard.dismiss();
    if (picking && canAttach) return attach(item);
    const { blob_id, mime, name } = item.blob;
    if (control)
      void run(() =>
        native.openFile(generation, 'blob', blob_id, mime, name || t(fileTypeLabel(mime))),
      );
    else setMenu(item);
  }
  function exportItem(item: LibraryItem, action: 'share' | 'save') {
    setMenu(undefined);
    const { blob_id, mime, name } = item.blob;
    void run(() =>
      native.exportFile(generation, 'blob', blob_id, mime, name || t(fileTypeLabel(mime)), action),
    );
  }
  function cell({ item }: { item: LibraryItem }) {
    const name = fileCaption(item).label || t(fileTypeLabel(item.blob.mime));
    const label = picking ? [t('useInChat'), name].join(', ') : t('openFile', { name });
    const hold = () => {
      Keyboard.dismiss();
      native.touchFeedback('hold');
      setMenu(item);
    };
    const alternatives = {
      accessibilityActions: [{ name: 'longpress', label: t('more') }],
      onAccessibilityAction: () => setMenu(item),
    };
    const index = photoIndex.get(entryKey(item));
    const disabled = busy || replacing || refreshing;
    if (index !== undefined) {
      return (
        <PhotoTile
          disabled={disabled}
          photo={blobPhoto(generation, item.blob, t('fileImage'))}
          square={edge}
          thumbnailPolicy="derived"
          label={label}
          onHold={hold}
          alternatives={alternatives}
          lifted={selection?.index === index && !!selection.origin}
          allowDownload={allowPhotoDownloads && visible.has(entryKey(item)) && !selection && !menu}
          open={(origin) => {
            Keyboard.dismiss();
            if (picking && canAttach) return attach(item);
            if (!control) return setMenu(item);
            setSelection({ id: item.blob.blob_id, index, origin });
          }}
        />
      );
    }
    return (
      <Action
        testID="library-item"
        label={label}
        {...alternatives}
        disabled={disabled}
        delayLongPress={motion.hold}
        onLongPress={hold}
        onPress={() => open(item)}
        style={{
          width: grid ? edge : '100%',
          aspectRatio: grid ? 1 : undefined,
          borderRadius: radius.medium,
        }}
      >
        <LibraryFile item={item} grid={grid} />
      </Action>
    );
  }
  return (
    <View style={{ flex: 1 }} onLayout={(event) => setWidth(event.nativeEvent.layout.width)}>
      {width > 0 && (
        <FlatList
          key={columns}
          ref={list}
          testID="library-files"
          data={items}
          numColumns={columns}
          keyExtractor={entryKey}
          renderItem={cell}
          keyboardShouldPersistTaps="handled"
          keyboardDismissMode="on-drag"
          showsVerticalScrollIndicator={false}
          initialNumToRender={6}
          windowSize={5}
          columnWrapperStyle={grid ? { gap } : undefined}
          contentContainerStyle={{
            paddingHorizontal: inset,
            paddingVertical: space.small,
            gap: grid ? gap : space.tiny,
            flexGrow: 1,
          }}
          onViewableItemsChanged={onVisible}
          onEndReached={selection || menu ? undefined : results.more}
          onEndReachedThreshold={0.45}
          refreshing={refreshing}
          onRefresh={results.refresh}
          ListEmptyComponent={
            !loading && !failed ? (
              <EmptyState
                title={t(search ? 'libraryNoResults' : 'libraryNoFiles')}
                detail={!search && !category ? t('libraryEmpty') : undefined}
              />
            ) : null
          }
          ListFooterComponent={
            failed ? (
              <View style={{ alignItems: 'center', gap: space.medium, padding: space.regular }}>
                <Text tone="secondary">{t('libraryUnavailable')}</Text>
                <Action label={t('retry')} tone="surface" onPress={results.retry} />
              </View>
            ) : loading && !refreshing ? (
              <ActivityIndicator color={colors.secondary} style={{ padding: space.large }} />
            ) : null
          }
        />
      )}
      {menu && (
        <Sheet
          title={fileCaption(menu).label || t(fileTypeLabel(menu.blob.mime))}
          dismiss={() => setMenu(undefined)}
        >
          {control && (
            <Row
              icon={Paperclip}
              title={t('useInChat')}
              testID="library-attach"
              disabled={busy}
              onPress={() => attach(menu)}
            />
          )}
          <Row
            icon={MessageCircle}
            title={t('showInChat')}
            testID="library-source"
            onPress={() => showMessage(menu.position.event_id)}
          />
          {control && (
            <>
              <Row
                icon={Download}
                title={t('saveFile')}
                disabled={busy}
                onPress={() => exportItem(menu, 'save')}
              />
              <Row
                icon={Share}
                title={t('shareFile')}
                disabled={busy}
                onPress={() => exportItem(menu, 'share')}
              />
            </>
          )}
        </Sheet>
      )}
      {selection && (
        <LibraryGallery
          generation={generation}
          album={album}
          selection={selection}
          onSelect={setSelection}
          dismiss={() => setSelection(undefined)}
          attach={canAttach ? attach : undefined}
          showMessage={showMessage}
        />
      )}
    </View>
  );
}
