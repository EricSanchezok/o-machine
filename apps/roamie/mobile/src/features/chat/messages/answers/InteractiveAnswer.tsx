// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import {
  AnswerController,
  type AnswerElement,
  type AnswerRequest,
  answerLayout,
  elementKey,
  fitsThreeColumns,
  type GroupOptions,
  groupElements,
  isShortValue,
  type LayoutElement,
  needsFullRow,
  type ReadingSurface,
} from '@o-machine/interactive-answers';
import Maximize from 'lucide-react-native/icons/maximize-2';
import RotateCcw from 'lucide-react-native/icons/rotate-ccw';
import X from 'lucide-react-native/icons/x';
import ZoomIn from 'lucide-react-native/icons/zoom-in';
import ZoomOut from 'lucide-react-native/icons/zoom-out';
import {
  createContext,
  useCallback,
  useContext,
  useLayoutEffect,
  useMemo,
  useState,
  useSyncExternalStore,
} from 'react';
import {
  ActivityIndicator,
  Image,
  Keyboard,
  ScrollView,
  useWindowDimensions,
  View,
} from 'react-native';
import Animated, { FadeIn, FadeOut } from 'react-native-reanimated';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { request } from '../../../../bridge/client';
import { Action } from '../../../../design/primitives/Action';
import { Overlay } from '../../../../design/primitives/Overlay';
import { Text } from '../../../../design/primitives/Text';
import { ToggleRow } from '../../../../design/primitives/ToggleRow';
import { useTheme } from '../../../../design/Theme';
import { isNarrowColumn, motion, radius, size, space, typography } from '../../../../design/tokens';
import { useLanguage } from '../../../../i18n/Language';
import { Chart } from './AnswerChart';
import { AnswerChoice, Details } from './AnswerControls';
import { Illustration, Table } from './AnswerFigures';
import { AnswerInput, AnswerSlider } from './AnswerInputs';
import { CompleteTodo } from './CompleteTodo';

type Destination = {
  thread: string;
  active: boolean;
  prepareReply?: (text: string) => void;
};

export const AnswerDestination = createContext<Destination | null>(null);

export function InteractiveAnswer({
  generation,
  eventId,
  documentId,
  visible,
  connected,
}: {
  generation: string;
  eventId: string;
  documentId: string;
  visible: boolean;
  connected: boolean;
}) {
  const { colors, reduceMotion } = useTheme();
  const { t } = useLanguage();
  const destination = useContext(AnswerDestination);
  const thread = destination?.thread ?? '';
  const active = !!destination?.active;
  const screen = useWindowDimensions();
  const narrow = isNarrowColumn(screen.width, screen.fontScale);
  // The navigator is keyed by pairing and the row by occurrence and document.
  // A transport retry must not collapse a tall answer or move the reader.
  const send = useCallback(
    (input: AnswerRequest) => request(generation, 'interactive_answer', { request: input }),
    [generation],
  );
  const [controller] = useState(
    () => new AnswerController({ thread, event_id: eventId, document_id: documentId }, send),
  );
  const { view, busy, failed, inputEpoch } = useSyncExternalStore(
    controller.subscribe,
    controller.getSnapshot,
  );
  const canReply = !!destination?.prepareReply;
  const { body, expandedBody, lead, reply, inset, expandable, zoomable } = useMemo(
    () => answerLayout(view?.elements ?? [], canReply),
    [view, canReply],
  );
  const [canvas, setCanvas] = useState<'inline' | 'open' | 'zoom'>('inline');
  const safe = useSafeAreaInsets();
  const expanded = canvas !== 'inline';
  const zoom = canvas === 'zoom';
  const resets = !!view && view.reset !== 'hidden';
  const showTools = resets || expandable;
  function closeCanvas() {
    setCanvas('inline');
  }
  useLayoutEffect(
    () => controller.observe(send, active && (visible || expanded), connected),
    [controller, send, active, visible, expanded, connected],
  );

  function group(
    nodes: AnswerElement[],
    { columns = false, surface = 'message', reserveTools = false }: GroupOptions = {},
  ) {
    const horizontal = columns && !narrow;
    const columnWidth = horizontal && fitsThreeColumns(nodes) ? '29%' : '46%';
    return (
      <View
        style={{
          gap: space.medium,
          flexDirection: horizontal ? 'row' : 'column',
          flexWrap: horizontal ? 'wrap' : 'nowrap',
        }}
      >
        {groupElements(nodes, columns).map((node, position) => {
          const content = render(node, surface);
          if (!content) return null;
          const key = elementKey(node, position);
          return (
            <View
              key={key}
              style={[
                horizontal && { flexGrow: 1, flexBasis: needsFullRow(node) ? '100%' : columnWidth },
                reserveTools && position === 0 && { paddingRight: size.action },
                // The list anchors messages at the bottom. Leave a second line
                // for a changing caption so the slider stays under the finger.
                resets &&
                  node.type === 'Text' &&
                  node === body.at(-1) &&
                  surface === 'message' && {
                    minHeight: Math.ceil(typography.detail.lineHeight * screen.fontScale * 2),
                  },
              ]}
            >
              {content}
            </View>
          );
        })}
      </View>
    );
  }

  function render(node: LayoutElement, surface: ReadingSurface = 'message') {
    const enlarged = surface === 'canvas';
    const { update } = controller;
    switch (node.type) {
      case 'Row':
      case 'Grid':
      case 'Stack':
        return group(node.children, { columns: node.type !== 'Stack', surface });
      case 'Details':
        return (
          <Details title={node.label}>
            {group(node.children, { surface: enlarged ? 'canvas' : 'details' })}
          </Details>
        );
      case 'Section':
        return (
          <View style={{ gap: space.small }}>
            <Text variant="action">{node.label}</Text>
            {group(node.children, { surface })}
          </View>
        );
      case 'Heading':
        return (
          <Text variant="action" accessibilityRole="header">
            {node.text}
          </Text>
        );
      case 'Text':
        return <Text variant="detail">{node.text}</Text>;
      case 'Metric':
        return (
          <View style={{ gap: space.hair }}>
            <Text variant="detail" tone="secondary">
              {node.label}
            </Text>
            <Text
              variant={isShortValue(node.value) ? 'heading' : 'action'}
              style={{ fontVariant: ['tabular-nums'] }}
            >
              {node.value}
            </Text>
          </View>
        );
      case 'Chart':
        return <Chart chart={node} surface={surface} />;
      case 'Table':
        return <Table table={node} preview={surface === 'message'} />;
      case 'Diagram':
      case 'Drawing':
        return (
          <Illustration disabled={failed} figure={node} update={update} zoom={enlarged && zoom} />
        );
      case 'Image': {
        const large = enlarged && zoom;
        const picture = (
          <Image
            source={{ uri: view?.images[node.source] }}
            resizeMode="contain"
            accessibilityLabel={node.label}
            accessible
            style={{
              height: large ? screen.width * 1.6 : enlarged ? screen.height * 0.5 : 200,
              width: large ? screen.width * 2 : '100%',
              borderRadius: radius.medium,
            }}
          />
        );
        return large ? (
          <ScrollView horizontal nestedScrollEnabled>
            {picture}
          </ScrollView>
        ) : (
          picture
        );
      }
      case 'NumberInput':
      case 'TextInput':
        return <AnswerInput key={inputEpoch} disabled={failed} field={node} update={update} />;
      case 'Slider':
        return <AnswerSlider disabled={failed} slider={node} update={update} busy={busy} />;
      case 'Toggle':
        return (
          <ToggleRow
            disabled={failed}
            title={node.label}
            checked={node.value}
            change={(value) => update({ type: 'change', id: node.id, value })}
          />
        );
      case 'Select':
      case 'Tabs':
        return (
          <AnswerChoice
            key={inputEpoch}
            disabled={failed}
            choice={node}
            update={update}
            compact={narrow}
          />
        );
      case 'LocalButton':
        return (
          <Action
            label={node.label}
            tone="surface"
            disabled={failed}
            onPress={() => update({ type: 'press', id: node.id })}
          />
        );
      case 'Continue':
        return (
          <Action
            label={t('answerContinue')}
            tone="primary"
            disabled={busy || failed}
            onPress={() => destination?.prepareReply?.(node.message)}
          />
        );
      case 'CompleteTodo':
        return canReply && connected && !failed ? (
          <CompleteTodo key={generation} generation={generation} target={node} />
        ) : null;
    }
  }

  if (!destination) return null;
  if (view && !failed && !reply && !lead && !body.length && !resets) return null;
  const showReset = view?.reset === 'modified' && !failed;
  const reset = resets && (
    <View
      pointerEvents={showReset ? 'box-none' : 'none'}
      style={{ width: size.action, height: size.action }}
    >
      {showReset && (
        <Animated.View
          pointerEvents="box-none"
          entering={reduceMotion ? undefined : FadeIn.duration(motion.fade)}
          exiting={reduceMotion ? undefined : FadeOut.duration(motion.fade)}
        >
          <Action
            iconOnly
            icon={RotateCcw}
            tone="subtle"
            testID="answer-reset"
            disabled={busy || failed}
            label={t('answerReset')}
            onPress={() => {
              Keyboard.dismiss();
              controller.update({ type: 'reset' });
            }}
          />
        </Animated.View>
      )}
    </View>
  );
  const recovery =
    failed &&
    (!connected ? (
      <Text variant="detail" tone="secondary">
        {t('answerOffline')}
      </Text>
    ) : (
      <View
        style={{
          flexDirection: 'row',
          alignItems: 'center',
          justifyContent: 'space-between',
          gap: space.small,
        }}
      >
        <Text variant="detail" tone="secondary" style={{ flexShrink: 1 }}>
          {t(view ? 'answerChanged' : 'answerUnavailable')}
        </Text>
        <Action disabled={busy} label={t('retry')} onPress={controller.open} tone="subtle" />
      </View>
    ));
  const floating = !lead && !expandable && resets;
  return (
    <View
      testID="interactive-answer"
      style={[
        { width: '100%', gap: space.small },
        inset && {
          backgroundColor: colors.panel,
          borderRadius: radius.medium,
          padding: space.medium,
        },
      ]}
    >
      {!view && !failed && (
        <View style={{ height: size.action, justifyContent: 'center', alignItems: 'flex-start' }}>
          {visible && (
            <ActivityIndicator
              accessibilityLabel={t('loading')}
              color={colors.secondary}
              size="small"
            />
          )}
        </View>
      )}
      {(lead || showTools) && (
        <View
          pointerEvents="box-none"
          style={[
            { flexDirection: 'row', alignItems: 'center' },
            floating && {
              position: 'absolute',
              top: inset ? space.medium : 0,
              right: inset ? space.medium : 0,
              zIndex: 1,
            },
          ]}
        >
          {lead && <View style={{ flex: 1 }}>{render(lead)}</View>}
          <View pointerEvents="box-none" style={{ marginLeft: 'auto', flexDirection: 'row' }}>
            {reset}
            {expandable && (
              <Action
                iconOnly
                icon={Maximize}
                tone="subtle"
                label={t('answerEnlarge')}
                testID="answer-expand"
                onPress={() => {
                  Keyboard.dismiss();
                  setCanvas('open');
                }}
              />
            )}
          </View>
        </View>
      )}
      {body.length > 0 && group(body, { reserveTools: floating })}
      {recovery}
      {reply && !failed && render(reply)}
      {expanded && (
        <Overlay dismiss={closeCanvas}>
          <Animated.View
            style={{
              flex: 1,
              backgroundColor: colors.canvas,
              paddingTop: safe.top,
              paddingLeft: safe.left,
              paddingRight: safe.right,
            }}
            entering={reduceMotion ? undefined : FadeIn.duration(motion.fade)}
          >
            <View
              style={{
                flexDirection: 'row',
                alignItems: 'center',
                paddingLeft: space.regular,
                paddingRight: space.tiny,
                minHeight: size.bar,
              }}
            >
              <Text
                variant="action"
                accessibilityRole="header"
                numberOfLines={2}
                style={{ flex: 1 }}
              >
                {lead?.type === 'Heading' ? lead.text : t('answerExpanded')}
              </Text>
              {reset}
              {zoomable && (
                <Action
                  iconOnly
                  icon={zoom ? ZoomOut : ZoomIn}
                  label={t(zoom ? 'answerZoomOut' : 'answerZoomIn')}
                  tone="subtle"
                  onPress={() => setCanvas(zoom ? 'open' : 'zoom')}
                />
              )}
              <Action iconOnly icon={X} label={t('close')} onPress={closeCanvas} />
            </View>
            <ScrollView
              keyboardShouldPersistTaps="handled"
              keyboardDismissMode="on-drag"
              contentContainerStyle={{
                paddingHorizontal: space.medium,
                paddingTop: space.medium,
                paddingBottom: space.section + safe.bottom,
                gap: space.medium,
              }}
            >
              {lead?.type === 'Metric' && render(lead)}
              {group(expandedBody, { surface: 'canvas' })}
              {recovery}
            </ScrollView>
          </Animated.View>
        </Overlay>
      )}
    </View>
  );
}
