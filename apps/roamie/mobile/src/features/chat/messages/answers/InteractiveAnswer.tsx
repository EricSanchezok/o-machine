// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import {
  AnswerController,
  type AnswerElement,
  type AnswerRequest,
  answerLayout,
  elementKey,
  groupPaths,
  type LayoutElement,
  needsFullRow,
} from '@o-machine/interactive-answers';
import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useLayoutEffect,
  useState,
  useSyncExternalStore,
} from 'react';
import { ActivityIndicator, Image, useWindowDimensions, View } from 'react-native';
import { request } from '../../../../bridge/client';
import { Action } from '../../../../design/primitives/Action';
import { Text } from '../../../../design/primitives/Text';
import { ToggleRow } from '../../../../design/primitives/ToggleRow';
import { useTheme } from '../../../../design/Theme';
import { isNarrowColumn, radius, space } from '../../../../design/tokens';
import { useLanguage } from '../../../../i18n/Language';
import { Chart } from './AnswerChart';
import { Diagram, Table } from './AnswerFigures';
import { AnswerInput, AnswerSlider } from './AnswerInputs';
import { CompleteTodo } from './CompleteTodo';

type Destination = {
  thread: string;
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
  const { colors } = useTheme();
  const { t } = useLanguage();
  const destination = useContext(AnswerDestination);
  const thread = destination?.thread ?? 'history';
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
  useLayoutEffect(() => controller.reconnect(send), [controller, send]);
  const { view, busy, failed } = useSyncExternalStore(controller.subscribe, controller.getSnapshot);
  const { body, reply } = answerLayout(view?.elements ?? [], !!destination?.prepareReply);
  useEffect(() => {
    // A prepared answer remains usable even while the transport reconnects.
    if (visible && (connected || !controller.getSnapshot().failed)) controller.open();
  }, [visible, connected, controller]);

  function group(nodes: AnswerElement[], columns = false) {
    const horizontal = columns && !narrow;
    return (
      <View
        style={{
          gap: space.medium,
          flexDirection: horizontal ? 'row' : 'column',
          flexWrap: horizontal ? 'wrap' : 'nowrap',
        }}
      >
        {groupPaths(nodes, columns).map((node, position) => {
          const content = render(node);
          if (!content) return null;
          const key = elementKey(node, position);
          return (
            <View
              key={key}
              style={horizontal && { flexGrow: 1, flexBasis: needsFullRow(node) ? '100%' : '46%' }}
            >
              {content}
            </View>
          );
        })}
      </View>
    );
  }

  function render(node: LayoutElement) {
    const { update } = controller;
    switch (node.type) {
      case 'Row':
      case 'Grid':
      case 'Stack':
        return group(node.children, node.type !== 'Stack');
      case 'Section':
        return (
          <View style={{ gap: space.small }}>
            <Text variant="action">{node.label}</Text>
            {group(node.children)}
          </View>
        );
      case 'Heading':
        return (
          <Text variant="title" accessibilityRole="header">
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
            <Text variant="heading" style={{ fontVariant: ['tabular-nums'] }}>
              {node.value}
            </Text>
          </View>
        );
      case 'Chart':
        return <Chart chart={node} />;
      case 'Table':
        return <Table table={node} />;
      case 'Diagram':
        return <Diagram paths={node.paths} />;
      case 'Image':
        return (
          <Image
            source={{ uri: view?.images[node.source] }}
            resizeMode="contain"
            accessibilityLabel={node.label}
            accessible
            style={{ height: 200, width: '100%', borderRadius: radius.medium }}
          />
        );
      case 'NumberInput':
      case 'TextInput':
        return <AnswerInput field={node} update={update} />;
      case 'Slider':
        return <AnswerSlider slider={node} update={update} busy={busy} />;
      case 'Toggle':
        return (
          <ToggleRow
            title={node.label}
            checked={node.value}
            change={(value) => update({ type: 'change', id: node.id, value })}
          />
        );
      case 'Select':
      case 'Tabs':
        return (
          <View style={{ gap: space.small }}>
            <Text variant="row">{node.label}</Text>
            <View style={{ flexDirection: 'row', flexWrap: 'wrap', gap: space.snug }}>
              {node.options.map((option) => (
                <Action
                  key={option}
                  label={option}
                  accessibilityState={{ selected: option === node.value }}
                  tone={option === node.value ? 'primary' : 'surface'}
                  style={{ flexGrow: node.type === 'Tabs' ? 1 : 0, flexShrink: 1 }}
                  onPress={() => update({ type: 'change', id: node.id, value: option })}
                />
              ))}
            </View>
          </View>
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
        return destination?.prepareReply && !failed ? (
          <CompleteTodo key={generation} generation={generation} target={node} />
        ) : null;
    }
  }

  if (view && !failed && !reply && !body.length && view.reset === 'hidden') return null;
  const continueAction = reply && render(reply);
  return (
    <View
      testID="interactive-answer"
      style={{
        width: '100%',
        gap: space.small,
        backgroundColor: colors.incoming,
        borderRadius: radius.message,
        padding: space.regular,
      }}
    >
      {body.length > 0 && group(body)}
      {!view && !failed && (
        <View style={{ height: 54, justifyContent: 'center' }}>
          {visible && (
            <ActivityIndicator accessibilityLabel={t('loading')} color={colors.secondary} />
          )}
        </View>
      )}
      {failed ? (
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
          <Action label={t('retry')} onPress={controller.open} tone="surface" />
        </View>
      ) : (
        view &&
        (continueAction || view.reset !== 'hidden') && (
          <View
            style={{
              flexDirection: narrow ? 'column' : 'row',
              alignItems: 'center',
              justifyContent: 'center',
              gap: space.small,
            }}
          >
            {continueAction && (
              <View style={narrow ? { width: '100%' } : { flex: 1 }}>{continueAction}</View>
            )}
            {view.reset !== 'hidden' && (
              <Action
                label={t('answerReset')}
                disabled={busy || view.reset === 'initial'}
                onPress={() => controller.update({ type: 'reset' })}
              />
            )}
          </View>
        )
      )}
    </View>
  );
}
