// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import CircleStop from 'lucide-react-native/icons/circle-stop';
import MoreHorizontal from 'lucide-react-native/icons/ellipsis';
import Pencil from 'lucide-react-native/icons/pencil';
import Trash2 from 'lucide-react-native/icons/trash';
import { useEffect, useMemo, useReducer, useRef, useState } from 'react';
import { View } from 'react-native';
import {
  type BotConfirmation,
  BotHistoryCursor,
  botReading,
  initialReading,
  retainBotConfirmation,
} from '../../bridge/botReading';
import { native, observeBot } from '../../bridge/client';
import { notificationOptions, toggleBot } from '../../bridge/notifications';
import { useCommand } from '../../bridge/operations';
import type { ActiveHome, BotTarget } from '../../bridge/types';
import { useNotifications } from '../../bridge/useNotifications';
import { Action, Row } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { Field } from '../../design/primitives/Field';
import { useKeyboardLayout } from '../../design/primitives/keyboard';
import { Page, usePageBack } from '../../design/primitives/Page';
import { Sheet } from '../../design/primitives/Sheet';
import { Text } from '../../design/primitives/Text';
import { ToggleRow } from '../../design/primitives/ToggleRow';
import { useTheme } from '../../design/Theme';
import { useLanguage } from '../../i18n/Language';
import { BotFeed } from './BotFeed';
import { ClosedBotDraft } from './composer/ClosedBotDraft';
import { Composer } from './composer/Composer';
import { useEditor } from './composer/useEditor';
import { AnswerDestination } from './messages/answers/InteractiveAnswer';
import { JumpToLatest } from './messages/JumpToLatest';
import { ProgressChoice } from './progress/ProgressChoice';
import { botItems } from './timeline/botConversation';
import { visibleAnswer } from './timeline/messageParts';
import { useConversationList } from './timeline/useConversationList';

let nextOpening = 0;

export function BotThreadScreen({
  home,
  visible,
  bot,
  back,
}: {
  home: ActiveHome;
  visible: boolean;
  bot: BotTarget;
  back: () => void;
}) {
  const { t } = useLanguage();
  const { reduceMotion } = useTheme();
  const { constrained } = useKeyboardLayout();
  const showDialog = useDialog();
  const pending = useRef<BotConfirmation | undefined>(undefined);
  const { generation } = home.session;
  const id = bot.bot_id;
  const editor = useEditor(home.active, id);
  const [focusRequest, setFocusRequest] = useState(0);
  const [mode, setMode] = useState<'menu' | 'rename'>();
  const [reading, dispatch] = useReducer(botReading, {
    ...initialReading,
    name: bot.name,
    status: bot.status,
  });
  const currentName = reading.name ?? bot.name;
  const closed = reading.status === 'closed';
  const { live, history, viewport } = reading;
  const canObserve = home.session.environment.data === 'connected';
  const connection = canObserve ? reading.connection : 'reconnecting';
  const connected = connection === 'connected' && live?.generation === generation;
  let emptyHint: string | undefined;
  if (!canObserve) emptyHint = t(closed ? 'botHistoryOffline' : 'botDraftOffline');
  else if (connected && !closed) emptyHint = t('botStart');
  const [attempt, setAttempt] = useState(0);
  // The route is keyed by pairing and Bot, not by the transient transport.
  const timeline = history ?? live;
  const items = useMemo(() => botItems(timeline?.rows ?? []), [timeline]);
  const list = useConversationList(items, !!history);
  const cursor = useRef<BotHistoryCursor | undefined>(undefined);
  const { run, busy, report } = useCommand();
  const paging = useCommand();

  useEffect(() => {
    setMode(undefined);
    dispatch({ kind: 'open' });
    if (!canObserve) return;
    let active = true;
    const opening = `${++nextOpening}/${attempt}`;
    const pages = new BotHistoryCursor((action) => native.bot(generation, id, action, opening));
    cursor.current = pages;
    const subscription = observeBot(generation, id, opening, (update) => {
      if (!active) return;
      pending.current = retainBotConfirmation(pending.current, update);
      dispatch({ kind: 'snapshot', update });
      if (update.connection !== 'connected' || update.status === 'closed') setMode(undefined);
    });
    void native.bot(generation, id, 'open', opening).catch(() => {
      if (active) dispatch({ kind: 'failed' });
    });
    return () => {
      active = false;
      pages.close();
      cursor.current = undefined;
      pending.current = undefined;
      subscription.remove();
      void native.bot(generation, id, 'leave', opening).catch(() => {});
    };
  }, [canObserve, generation, id, attempt]);
  // Android can deliver Back before the preceding touch release reaches JS.
  // Keep a discard prompt only while the selection is actually unsent.
  const [leaving, setLeaving] = useState(false);
  function leave() {
    if (editor.attachments.hasUnsent) setLeaving(true);
    else back();
  }
  usePageBack(leave);

  useEffect(() => {
    if (!leaving) return;
    if (!editor.hasUnsentFiles) {
      back();
      return;
    }
    return showDialog(t('discardSelection'), undefined, [
      { text: t('cancel'), style: 'cancel', onPress: () => setLeaving(false) },
      { text: t('discard'), style: 'destructive', onPress: back },
    ]);
  }, [leaving, editor.hasUnsentFiles, back, showDialog, t]);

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
  function loadEarlier() {
    const pages = cursor.current;
    if (!pages) return;
    void paging.run(async () => {
      list.pause();
      const page = await pages.earlier();
      if (page) dispatch({ kind: 'earlier', page, viewport });
    });
  }

  function returnToLatest() {
    dispatch({ kind: 'latest' });
    list.goToLatest(!history && !reduceMotion);
    void cursor.current?.latest().catch((error) => {
      // Reopen both cursors if the native snapshot could not be reset.
      report(error);
      setAttempt((previous) => previous + 1);
    });
  }

  const jumpInHeader =
    !constrained &&
    list.showJump &&
    list.rows.some(
      ({ key, row }) => row.kind === 'message' && visibleAnswer(list.visibleKeys, key, row.parts),
    );
  const jump = !constrained && list.showJump && (
    <JumpToLatest inHeader={jumpInHeader} onPress={returnToLatest} />
  );
  return (
    <Page
      title={currentName}
      back={leave}
      scroll={false}
      action={
        <View style={{ flexDirection: 'row' }}>
          {jumpInHeader && jump}
          {connected && !closed && (
            <Action
              label={t('more')}
              iconOnly
              icon={MoreHorizontal}
              tone="floating"
              onPress={() => setMode('menu')}
            />
          )}
        </View>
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
      <AnswerDestination
        value={{
          thread: `bot/${id}`,
          active: visible,
          prepareReply:
            !closed && editor.ready && !editor.locked && !editor.saveFailed
              ? (text) => {
                  if (editor.append(text)) setFocusRequest((current) => current + 1);
                  else showDialog(t('answerDraftFull'));
                }
              : undefined,
        }}
      >
        <BotFeed
          visible={visible && !mode && !leaving}
          generation={generation}
          viewport={list}
          reuseText={
            !closed && editor.ready && !editor.locked && !editor.saveFailed && !editor.text
              ? (text) => {
                  editor.change(text);
                  setFocusRequest((value) => value + 1);
                }
              : undefined
          }
          timeline={timeline}
          connected={connected}
          running={reading.status === 'running' && !history}
          emptyHint={emptyHint}
          constrained={constrained}
          paging={paging.busy}
          loadEarlier={loadEarlier}
          jump={!jumpInHeader && jump}
        />
      </AnswerDestination>
      {closed ? (
        <ClosedBotDraft draft={editor} generation={generation} bot={id} connected={connected} />
      ) : (
        <Composer
          {...editor}
          generation={generation}
          bot={id}
          control
          submitted={returnToLatest}
          focusRequest={focusRequest}
          placeholder={t('botFollowup', { name: currentName })}
          stopBot={connected && reading.status === 'running' ? () => confirm('stop') : undefined}
          canSubmit={connected}
        />
      )}
      {mode && (
        <Sheet title={currentName} dismiss={() => setMode(undefined)}>
          {mode === 'rename' ? (
            <BotNameEditor
              currentName={currentName}
              busy={busy}
              save={(name) =>
                void run(async () => {
                  await native.bot(generation, id, 'rename', name);
                  setMode(undefined);
                })
              }
            />
          ) : (
            <>
              <ProgressChoice home={home} bot={id} />
              <BotNotificationChoice generation={generation} id={id} />
              <Row
                title={t('rename')}
                icon={Pencil}
                disabled={busy}
                onPress={() => setMode('rename')}
              />
              {reading.status === 'running' && (
                <Row
                  title={t('stop')}
                  icon={CircleStop}
                  disabled={busy}
                  onPress={() => confirm('stop')}
                />
              )}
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

function BotNameEditor({
  currentName,
  busy,
  save,
}: {
  currentName: string;
  busy: boolean;
  save: (name: string) => void;
}) {
  const { t } = useLanguage();
  const [nameDraft, setNameDraft] = useState(currentName);
  const [reviewedName, setReviewedName] = useState(currentName);
  const proposedName = nameDraft.trim();
  return (
    <>
      <Field label={t('botName')} value={nameDraft} maxLength={80} onChangeText={setNameDraft} />
      {reviewedName !== currentName ? (
        <>
          <Text>{t('botNameConflict', { name: currentName })}</Text>
          <Action
            label={t('reviewNameDraft')}
            disabled={busy}
            tone="primary"
            onPress={() => setReviewedName(currentName)}
          />
          <Action
            label={t('useLatestName')}
            disabled={busy}
            onPress={() => {
              setReviewedName(currentName);
              setNameDraft(currentName);
            }}
          />
        </>
      ) : (
        <Action
          label={t('save')}
          busy={busy}
          tone="primary"
          disabled={!proposedName || proposedName === currentName}
          onPress={() => save(proposedName)}
        />
      )}
    </>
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
