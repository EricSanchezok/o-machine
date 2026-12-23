// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useEffect, useState } from 'react';
import { FlatList, Keyboard, View } from 'react-native';
import Animated, { FadeIn, FadeInDown } from 'react-native-reanimated';
import type { Timeline } from '../../bridge/types';
import { EdgeFade } from '../../design/primitives/EdgeFade';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { motion, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { HistoryBoundary } from './messages/HistoryBoundary';
import { JumpToLatest } from './messages/JumpToLatest';
import { BotTimelineRow } from './progress/BotTimelineRow';
import { ProcessSheet } from './progress/ProcessSheet';
import { ProcessSummary } from './progress/ProcessSummary';
import type { BotItem } from './timeline/botConversation';
import { useArrivals } from './timeline/useArrivals';
import type { useConversationList } from './timeline/useConversationList';

export function BotFeed({
  generation,
  viewport,
  timeline,
  connected,
  allowPhotoDownloads,
  running,
  emptyHint,
  constrained,
  paging,
  loadEarlier,
  returnToLatest,
  reuseText,
}: {
  generation: string;
  viewport: ReturnType<typeof useConversationList<BotItem>>;
  timeline?: Timeline;
  connected: boolean;
  allowPhotoDownloads: boolean;
  running: boolean;
  emptyHint?: string;
  constrained: boolean;
  paging: boolean;
  loadEarlier: () => void;
  returnToLatest: () => void;
  reuseText?: (text: string) => void;
}) {
  const { t } = useLanguage();
  const { reduceMotion } = useTheme();
  const { rows, newestFirst, following, events, showJump } = viewport;
  const entering = useArrivals(connected && following && !reduceMotion ? rows : undefined);
  const [input, setInput] = useState<string>();
  const [selection, setSelection] = useState<string>();
  const selected =
    selection && connected ? rows.find((item) => item.key === selection)?.row : undefined;
  useEffect(() => {
    if (!selected) setSelection(undefined);
  }, [selected]);
  const preview = connected ? timeline?.preview : undefined;
  const answer = preview && (preview.text || preview.truncated || preview.failed);
  const last = newestFirst[0]?.row;
  const working = connected && running && !answer;
  function inspect(key: string) {
    Keyboard.dismiss();
    setSelection(key);
  }

  return (
    <>
      <View style={{ flex: 1, display: constrained ? 'none' : 'flex' }}>
        <FlatList
          inverted
          data={newestFirst}
          keyExtractor={(item) => item.key}
          {...events}
          keyboardDismissMode="on-drag"
          keyboardShouldPersistTaps="handled"
          showsVerticalScrollIndicator={false}
          contentContainerStyle={{
            paddingHorizontal: space.regular,
            paddingVertical: space.medium,
            gap: space.tiny,
            flexGrow: 1,
            justifyContent: 'flex-end',
          }}
          ListEmptyComponent={
            emptyHint && !working && !answer ? (
              <Text
                tone="secondary"
                style={{ textAlign: 'center', paddingVertical: space.section }}
              >
                {emptyHint}
              </Text>
            ) : null
          }
          ListFooterComponent={
            connected && timeline && (timeline.next_before || viewport.browsingHistory) ? (
              <HistoryBoundary
                atStart={!timeline.next_before}
                loading={paging}
                loadEarlier={loadEarlier}
              />
            ) : null
          }
          renderItem={({ item }) => (
            <Animated.View
              entering={entering.has(item.key) ? FadeInDown.duration(motion.reveal) : undefined}
            >
              <BotTimelineRow
                expanded={input === item.key}
                selectInput={setInput}
                reuseText={reuseText}
                item={item}
                allowPhotoDownloads={
                  allowPhotoDownloads && !constrained && viewport.visibleKeys.has(item.key)
                }
                working={working && last === item.row}
                generation={generation}
                inspect={inspect}
              />
            </Animated.View>
          )}
          ListHeaderComponent={
            answer && preview ? (
              <Animated.View
                entering={reduceMotion ? undefined : FadeIn.duration(motion.fade)}
                style={{ gap: space.tiny }}
              >
                {!!preview.text && <Text variant="message">{preview.text}</Text>}
                {preview.truncated && (
                  <Text tone="secondary" variant="caption">
                    {t('previewPartial')}
                  </Text>
                )}
                {preview.failed && (
                  <Text tone="danger" variant="caption">
                    {t('previewFailed')}
                  </Text>
                )}
              </Animated.View>
            ) : working && last?.kind !== 'process' ? (
              <ProcessSummary />
            ) : null
          }
        />
        <EdgeFade edge="top" height={space.small} />
        <EdgeFade edge="bottom" height={space.medium} />
        {showJump && <JumpToLatest onPress={returnToLatest} />}
      </View>
      {selection && selected?.kind === 'process' && (
        <ProcessSheet key={selection} block={selected} dismiss={() => setSelection(undefined)} />
      )}
    </>
  );
}
