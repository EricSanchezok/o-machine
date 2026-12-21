// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ChevronDown from 'lucide-react-native/icons/chevron-down';
import CircleStop from 'lucide-react-native/icons/circle-stop';
import MoreHorizontal from 'lucide-react-native/icons/ellipsis';
import Pencil from 'lucide-react-native/icons/pencil';
import Trash2 from 'lucide-react-native/icons/trash';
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
import { useKeyboardLayout } from '../../design/primitives/keyboard';
import { Page } from '../../design/primitives/Page';
import { Sheet } from '../../design/primitives/Sheet';
import { Text } from '../../design/primitives/Text';
import { ToggleRow } from '../../design/primitives/ToggleRow';
import { useTheme } from '../../design/Theme';
import { space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { ClosedBotDraft } from './composer/ClosedBotDraft';
import { Composer } from './composer/Composer';
import { useEditor } from './composer/useEditor';
import { BotTimelineRow } from './progress/BotTimelineRow';
import { ProgressChoice } from './progress/ProgressChoice';
import { useConversationList } from './timeline/useConversationList';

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
  const { reduceMotion } = useTheme();
  const { constrained } = useKeyboardLayout();
  const showDialog = useDialog();
  const pending = useRef<BotConfirmation | undefined>(undefined);
  const { generation } = home.session;
  const id = bot.bot_id;
  const editor = useEditor(home.active, id);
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
  const [attempt, setAttempt] = useState(0);
  const timeline = canObserve && live?.generation === generation ? (history ?? live) : undefined;
  // The header already reports observer startup, retries and connection loss.
  let emptyHint: string | undefined;
  if (timeline) emptyHint = t('empty');
  else if (!canObserve) emptyHint = t(closed ? 'botHistoryOffline' : 'botDraftOffline');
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
    goToLatest(!history && !reduceMotion);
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
            tone="floating"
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
          gap: space.small,
          padding: space.regular,
          flexGrow: 1,
          justifyContent: 'flex-end',
        }}
        ListEmptyComponent={emptyHint ? <Text tone="secondary">{emptyHint}</Text> : null}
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
        renderItem={({ item }) => (
          <BotTimelineRow row={item} generation={generation} onToggle={anchorDetails} />
        )}
        ListHeaderComponent={
          timeline?.preview &&
          (timeline.preview.text || timeline.preview.truncated || timeline.preview.failed) ? (
            <View style={{ gap: space.tiny }}>
              <Text tone="secondary" variant="caption">
                {t(timeline.preview.truncated ? 'previewPartial' : 'preview')}
              </Text>
              {!!timeline.preview.text && <Text>{timeline.preview.text}</Text>}
              {timeline.preview.failed && (
                <Text tone="danger" variant="caption">
                  {t('previewFailed')}
                </Text>
              )}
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
