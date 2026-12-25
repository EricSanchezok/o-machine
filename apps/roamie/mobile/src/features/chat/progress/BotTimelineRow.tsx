// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Check from 'lucide-react-native/icons/check';
import Copy from 'lucide-react-native/icons/copy';
import Pencil from 'lucide-react-native/icons/pencil';
import ShareIcon from 'lucide-react-native/icons/share';
import { Share, View } from 'react-native';
import Animated, { FadeIn } from 'react-native-reanimated';
import { native } from '../../../bridge/client';
import { draftTextLimit } from '../../../bridge/editor';
import { useCommand, useCopyText } from '../../../bridge/operations';
import { Action } from '../../../design/primitives/Action';
import { Text } from '../../../design/primitives/Text';
import { useTheme } from '../../../design/Theme';
import { motion, space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import { MessageBody } from '../messages/MessageBody';
import { type BotItem, botDisplayParts, botMessageStyle } from '../timeline/botConversation';
import { ProcessSummary } from './ProcessSummary';

export function BotTimelineRow({
  item,
  generation,
  inViewport,
  connected,
  expanded,
  selectInput,
  reuseText,
  working,
  inspect,
}: {
  item: BotItem;
  generation: string;
  inViewport: boolean;
  connected: boolean;
  expanded: boolean;
  selectInput: (id?: string) => void;
  reuseText?: (text: string) => void;
  working: boolean;
  inspect: (key: string) => void;
}) {
  const { t } = useLanguage();
  const { row } = item;
  if (row.kind === 'process') {
    return <ProcessSummary block={row} working={working} open={() => inspect(item.key)} />;
  }

  const { incoming, label } = botMessageStyle(row.origin);
  const text = row.parts.flatMap((part) => (part.kind === 'text' ? [part.text] : [])).join('\n');
  const canReuse =
    row.origin === 'this_device' &&
    row.parts.every((part) => part.kind === 'text') &&
    text.length <= draftTextLimit;
  function toggle(held: boolean) {
    if (held) native.touchFeedback('hold');
    selectInput(expanded && !held ? undefined : item.key);
  }
  return (
    <View style={{ gap: space.tiny, paddingVertical: space.snug }}>
      {label && (
        <Text
          variant="caption"
          tone="secondary"
          style={{ textAlign: 'right', paddingRight: space.small }}
        >
          {t(label)}
        </Text>
      )}
      <MessageBody
        eventId={row.event_id}
        conversation="bot"
        inViewport={inViewport}
        connected={connected}
        parts={botDisplayParts(row, t, expanded)}
        inputMenu={incoming ? undefined : { expanded, toggle }}
        user={!incoming}
        generation={generation}
        interrupted={row.interrupted}
      />
      {!!text && (incoming || expanded) && (
        <TextActions
          text={text}
          incoming={incoming}
          reuse={
            canReuse && reuseText
              ? () => {
                  selectInput();
                  reuseText(text);
                }
              : undefined
          }
        />
      )}
    </View>
  );
}

function TextActions({
  text,
  incoming,
  reuse,
}: {
  text: string;
  incoming: boolean;
  reuse?: () => void;
}) {
  const { t } = useLanguage();
  const { reduceMotion } = useTheme();
  const { copied, copy } = useCopyText(text);
  const { run } = useCommand();
  const alignment = incoming
    ? { justifyContent: 'flex-start' as const, paddingLeft: space.tiny }
    : undefined;
  return (
    <Animated.View
      entering={incoming || reduceMotion ? undefined : FadeIn.duration(motion.fade)}
      style={{ flexDirection: 'row', alignSelf: incoming ? 'flex-start' : 'flex-end' }}
    >
      {reuse && (
        <Action
          iconOnly
          icon={Pencil}
          testID="reuse-message"
          tone="subtle"
          label={t('reuseMessage')}
          onPress={reuse}
        />
      )}
      <Action
        iconOnly
        style={alignment}
        icon={copied ? Check : Copy}
        tone="subtle"
        label={t(copied ? 'copied' : 'copyMessage')}
        accessibilityLiveRegion="polite"
        onPress={copy}
      />
      {incoming && (
        <Action
          iconOnly
          style={alignment}
          icon={ShareIcon}
          tone="subtle"
          label={t('shareMessage')}
          onPress={() => run(() => Share.share({ message: text }))}
        />
      )}
    </Animated.View>
  );
}
