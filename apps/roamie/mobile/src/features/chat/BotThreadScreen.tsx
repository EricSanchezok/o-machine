// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import {
  ChevronDown,
  CircleStop,
  ListChecks,
  MoreHorizontal,
  Pencil,
  Puzzle,
  Trash2,
} from 'lucide-react-native';
import { useEffect, useReducer, useRef, useState } from 'react';
import { FlatList, View } from 'react-native';
import {
  type BotConfirmation,
  botReading,
  initialReading,
  retainBotConfirmation,
} from '../../bridge/botReading';
import { native, observeBot } from '../../bridge/client';
import { notificationOptions, toggleBot } from '../../bridge/notifications';
import { useCommand } from '../../bridge/operations';
import type { ActiveHome, Bot, BotRow } from '../../bridge/types';
import { useNotifications } from '../../bridge/useNotifications';
import { Action, Row } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { Field } from '../../design/primitives/Field';
import { Page, Sheet, useKeyboardLayout } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { ToggleRow } from '../../design/primitives/ToggleRow';
import { space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { ClosedBotDraft } from './ClosedBotDraft';
import { Composer } from './Composer';
import { MessageBody } from './MessageBody';
import { ProgressChoice } from './ProgressChoice';
import { TimelineDetails } from './TimelineDetails';
import { type AnchorDetails, useConversationList } from './useConversationList';
import { useEditor } from './useEditor';

let nextOpening = 0;

export function BotThreadScreen({
  home,
  bot,
  back,
}: {
  home: ActiveHome;
  bot: Bot;
  back: () => void;
}) {
  const { t } = useLanguage();
  const { constrained } = useKeyboardLayout();
  const showDialog = useDialog();
  const pending = useRef<BotConfirmation | undefined>(undefined);
  const { generation } = home.session;
  const id = bot.bot_id;
  const editor = useEditor(home.active, id);
  const [mode, setMode] = useState<'menu' | 'rename'>();
  const [name, setName] = useState(bot.name);
  const [currentName, rename] = useState(bot.name);
  const [reading, dispatch] = useReducer(botReading, initialReading);
  const { live, history, viewport } = reading;
  const canObserve = home.session.environment.data === 'connected';
  const connection = canObserve ? reading.connection : 'reconnecting';
  const connected = connection === 'connected' && live?.generation === generation;
  // Permanent closure survives an observation restart on this keyed screen.
  const [closed, setClosed] = useState(bot.status === 'closed');
  const [attempt, setAttempt] = useState(0);
  const timeline = canObserve && live?.generation === generation ? (history ?? live) : undefined;
  const { list, newestFirst, following, anchorDetails, goToLatest, events } =
    useConversationList<BotRow>(timeline?.rows ?? [], !!history);
  const { run, busy } = useCommand();

  useEffect(() => {
    setMode(undefined);
    dispatch({ kind: 'open' });
    if (!canObserve) return;
    let active = true;
    const opening = `${++nextOpening}/${attempt}`;
    const subscription = observeBot(generation, id, opening, (update) => {
      if (!active) return;
      pending.current = retainBotConfirmation(pending.current, update);
      dispatch({ kind: 'snapshot', update });
      if (update.name) rename(update.name);
      if (update.status === 'closed') setClosed(true);
      if (update.connection !== 'connected' || update.status === 'closed') setMode(undefined);
    });
    void native.bot(generation, id, 'open', opening).catch(() => {
      if (active) dispatch({ kind: 'failed' });
    });
    return () => {
      active = false;
      pending.current = undefined;
      subscription.remove();
      void native.bot(generation, id, 'leave', opening).catch(() => {});
    };
  }, [canObserve, generation, id, attempt]);
  function confirm(action: BotConfirmation['action']) {
    if (
      !connected ||
      !reading.status ||
      closed ||
      (action === 'stop' && reading.status !== 'running')
    )
      return;
    const decision = { action, name: currentName, status: reading.status };
    pending.current = decision;
    setMode(undefined);
    const close = action === 'close';
    const subject = t(close ? 'closeBot' : 'stop');
    showDialog(subject, t(close ? 'closeConfirmation' : 'stopBot', { name: currentName }), [
      {
        text: t('cancel'),
        style: 'cancel',
        onPress: () => {
          pending.current = undefined;
        },
      },
      {
        text: subject,
        style: 'destructive',
        onPress: () =>
          run(async () => {
            if (pending.current !== decision) {
              showDialog(t('botChanged'));
              return;
            }
            pending.current = undefined;
            await native.bot(generation, id, action, '');
            if (close) back();
          }),
      },
    ]);
  }
  function returnToLatest() {
    if (history) {
      dispatch({ kind: 'latest' });
      void run(() => native.bot(generation, id, 'latest', ''));
    }
    goToLatest();
  }

  return (
    <Page
      title={currentName}
      back={back}
      scroll={false}
      action={
        connected &&
        !closed && (
          <Action
            label={t('more')}
            iconOnly
            icon={MoreHorizontal}
            onPress={() => setMode('menu')}
          />
        )
      }
    >
      {!constrained &&
        (connection === 'disconnected' ? (
          <Action tone="surface" label={t('retry')} onPress={() => setAttempt(attempt + 1)} />
        ) : (
          !connected && (
            <Text variant="detail" tone="secondary" style={{ textAlign: 'center' }}>
              {t(connection)}
            </Text>
          )
        ))}
      <FlatList
        style={{ display: constrained ? 'none' : 'flex' }}
        ref={list}
        inverted
        data={newestFirst}
        keyExtractor={(row, index) =>
          row.kind === 'message'
            ? `message-${row.event_id}`
            : `process-${row.first_event_id ?? index}`
        }
        {...events}
        keyboardDismissMode="on-drag"
        keyboardShouldPersistTaps="handled"
        contentContainerStyle={{
          gap: space.medium,
          padding: space.regular,
          flexGrow: 1,
          justifyContent: 'flex-end',
        }}
        ListEmptyComponent={
          <Text tone="secondary">
            {t(
              timeline
                ? 'empty'
                : !canObserve && !closed
                  ? 'botDraftOffline'
                  : connected
                    ? 'loading'
                    : connection === 'disconnected'
                      ? 'unavailable'
                      : 'awaitingSync',
            )}
          </Text>
        }
        ListFooterComponent={
          connected && timeline?.next_before ? (
            <Action
              label={t('earlier')}
              busy={busy}
              onPress={() =>
                run(async () => {
                  const page = await native.bot(generation, id, 'earlier', '');
                  if (page) dispatch({ kind: 'earlier', page: JSON.parse(page), viewport });
                })
              }
            />
          ) : null
        }
        renderItem={({ item }) =>
          item.kind === 'message' ? (
            <BotMessage onToggle={anchorDetails} row={item} generation={generation} />
          ) : (
            <ProcessBlock onToggle={anchorDetails} row={item} />
          )
        }
        ListHeaderComponent={
          timeline?.preview?.text ? (
            <View style={{ gap: space.tiny }}>
              <Text tone="secondary" variant="caption">
                {t('preview')}
              </Text>
              <Text>{timeline.preview.text}</Text>
            </View>
          ) : null
        }
      />
      {!following && !constrained && (
        <Action label={t('latest')} icon={ChevronDown} onPress={returnToLatest} />
      )}
      {closed ? (
        <ClosedBotDraft draft={editor} generation={generation} bot={id} connected={connected} />
      ) : (
        <Composer
          {...editor}
          generation={generation}
          bot={id}
          control
          submitted={returnToLatest}
          placeholder={t('botFollowup')}
          canSubmit={connected}
        />
      )}
      {mode && (
        <Sheet title={currentName} dismiss={() => setMode(undefined)}>
          {mode === 'rename' ? (
            <>
              <Field label={t('botName')} value={name} maxLength={80} onChangeText={setName} />
              <Action
                label={t('save')}
                busy={busy}
                tone="primary"
                disabled={!name.trim()}
                onPress={() =>
                  run(async () => {
                    await native.bot(generation, id, 'rename', name.trim());
                    rename(name.trim());
                    setMode(undefined);
                  })
                }
              />
            </>
          ) : (
            <>
              <ProgressChoice home={home} bot={id} />
              <BotNotificationChoice generation={generation} id={id} />
              <Row
                title={t('rename')}
                icon={Pencil}
                onPress={() => {
                  setName(currentName);
                  setMode('rename');
                }}
              />
              <Row
                title={t('stop')}
                icon={CircleStop}
                disabled={busy || reading.status !== 'running'}
                onPress={() => confirm('stop')}
              />
              <Row
                title={t('closeBot')}
                icon={Trash2}
                disabled={busy || !reading.status}
                destructive
                onPress={() => confirm('close')}
              />
            </>
          )}
        </Sheet>
      )}
    </Page>
  );
}

const inputLabels = {
  foreground: 'botInputMain',
  other_bot: 'botInputBot',
  other_source: 'botInputOther',
} as const;

function BotMessage({
  row,
  generation,
  onToggle,
}: {
  row: Extract<BotRow, { kind: 'message' }>;
  generation: string;
  onToggle: AnchorDetails;
}) {
  const { t } = useLanguage();
  const body = (
    <MessageBody
      parts={row.parts}
      plain={row.origin !== 'assistant'}
      user={row.origin === 'this_device'}
      generation={generation}
      interrupted={row.interrupted}
    />
  );
  if (row.origin === 'assistant' || row.origin === 'this_device') return body;
  if (row.origin === 'extension') {
    return (
      <TimelineDetails icon={Puzzle} title={t('botInputExtension')} onToggle={onToggle}>
        {body}
      </TimelineDetails>
    );
  }
  return (
    <View style={{ gap: space.tiny }}>
      <Text variant="caption" tone="secondary">
        {t(inputLabels[row.origin])}
      </Text>
      {body}
    </View>
  );
}

function ProcessBlock({
  row,
  onToggle,
}: {
  row: Extract<BotRow, { kind: 'process' }>;
  onToggle: AnchorDetails;
}) {
  const { t } = useLanguage();
  return (
    <TimelineDetails
      icon={ListChecks}
      title={t('taskProgress')}
      detail={t('stepCount', { count: row.steps.length })}
      onToggle={onToggle}
    >
      {row.steps.map((step, index) => (
        // biome-ignore lint/suspicious/noArrayIndexKey: repeated steps have no ID and are append-only.
        <Text key={`${step.kind}-${index}`} variant="detail">
          {step.kind === 'thinking'
            ? t('thinking')
            : [
                step.name,
                t(step.phase ?? 'unknownStep'),
                step.elapsed_ms !== null && t('durationMs', { time: step.elapsed_ms }),
              ]
                .filter(Boolean)
                .join(' · ')}
        </Text>
      ))}
      {row.interrupted && <Text tone="secondary">{t('interrupted')}</Text>}
    </TimelineDetails>
  );
}

function BotNotificationChoice({ generation, id }: { generation: string; id: string }) {
  const { directory, loading, save } = useNotifications(generation);
  const { t } = useLanguage();
  const { run, busy } = useCommand();
  if (!directory || directory.offline || !notificationOptions(directory).registered) return null;
  const preferences = directory.device.preferences;
  const followed = preferences.followed_bots;
  const checked = followed.includes(id);
  const limited = !checked && followed.length >= 64;
  return (
    <ToggleRow
      title={t('notificationFollowThis')}
      checked={checked}
      detail={limited ? t('notificationFollowLimit') : undefined}
      disabled={loading || busy || limited}
      change={() =>
        void run(() => save({ ...preferences, followed_bots: toggleBot(followed, id) }))
      }
    />
  );
}
