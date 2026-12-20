// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import {
  ChevronDown,
  CircleStop,
  ListChecks,
  MoreHorizontal,
  Pencil,
  Trash2,
} from 'lucide-react-native';
import { useEffect, useRef, useState } from 'react';
import { FlatList, View } from 'react-native';
import { native, observeBot } from '../../bridge/client';
import { notificationOptions, toggleBot } from '../../bridge/notifications';
import { useCommand } from '../../bridge/operations';
import type { ActiveHome, Bot, BotRow, Timeline } from '../../bridge/types';
import { useNotifications } from '../../bridge/useNotifications';
import { Action, Row } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { Field } from '../../design/primitives/Field';
import { Page, Sheet } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { ToggleRow } from '../../design/primitives/ToggleRow';
import { useTheme } from '../../design/Theme';
import { radius, size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { Composer } from './Composer';
import { MessageBody } from './MessageBody';
import { ProgressChoice } from './ProgressChoice';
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
  const showDialog = useDialog();
  const { generation } = home.session;
  const id = bot.bot_id;
  const editor = useEditor(generation, id);
  const [mode, setMode] = useState<'menu' | 'rename'>();
  const [name, setName] = useState(bot.name);
  const [currentName, rename] = useState(bot.name);
  const [live, setLive] = useState<Timeline>();
  const [history, setHistory] = useState<Timeline>();
  const [error, setError] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [following, setFollowing] = useState(true);
  const { run, busy } = useCommand();
  const list = useRef<FlatList<BotRow>>(null);

  useEffect(() => {
    let active = true;
    const opening = String(++nextOpening) + '/' + attempt;
    setHistory(undefined);
    setLive(undefined);
    const subscription = observeBot(generation, id, opening, (value) => {
      if (active) {
        setLive(value);
        setError(false);
      }
    });
    void native.bot(generation, id, 'open', opening).catch(() => {
      if (active) setError(true);
    });
    return () => {
      active = false;
      subscription.remove();
      void native.bot(generation, id, 'leave', opening).catch(() => {});
    };
  }, [generation, id, attempt]);
  const timeline = history ?? live;
  function confirm(close: boolean) {
    setMode(undefined);
    const subject = t(close ? 'closeBot' : 'stop');
    showDialog(subject, t(close ? 'closeConfirmation' : 'stopBot', { name: currentName }), [
      { text: t('cancel'), style: 'cancel' },
      {
        text: subject,
        style: 'destructive',
        onPress: () =>
          run(async () => {
            await native.bot(generation, id, close ? 'close' : 'stop', '');
            if (close) back();
          }),
      },
    ]);
  }
  return (
    <Page
      title={currentName}
      back={back}
      scroll={false}
      action={
        bot.status !== 'closed' && (
          <Action
            label={t('more')}
            iconOnly
            icon={MoreHorizontal}
            onPress={() => setMode('menu')}
          />
        )
      }
    >
      {error && (
        <Action tone="surface" label={t('retry')} onPress={() => setAttempt(attempt + 1)} />
      )}
      <FlatList
        ref={list}
        data={timeline?.rows ?? []}
        keyExtractor={(row, index) =>
          row.kind === 'message'
            ? 'message-' + row.event_id
            : 'process-' + (row.first_event_id ?? index)
        }
        onScroll={({ nativeEvent: e }) =>
          setFollowing(
            e.contentSize.height - e.contentOffset.y - e.layoutMeasurement.height < size.bar,
          )
        }
        maintainVisibleContentPosition={{ minIndexForVisible: 0 }}
        onContentSizeChange={() => {
          if (!history && following) list.current?.scrollToEnd({ animated: false });
        }}
        contentContainerStyle={{ gap: space.medium, padding: space.regular, flexGrow: 1 }}
        ListEmptyComponent={<Text tone="secondary">{t(timeline ? 'empty' : 'loading')}</Text>}
        ListHeaderComponent={
          timeline?.next_before ? (
            <Action
              label={t('earlier')}
              busy={busy}
              onPress={() =>
                run(async () => {
                  const page = await native.bot(generation, id, 'earlier', '');
                  if (page) setHistory(JSON.parse(page));
                })
              }
            />
          ) : null
        }
        renderItem={({ item }) =>
          item.kind === 'message' ? (
            <MessageBody
              parts={item.parts}
              user={item.origin === 'this_device'}
              generation={generation}
              interrupted={item.interrupted}
            />
          ) : (
            <ProcessBlock row={item} />
          )
        }
        ListFooterComponent={
          timeline?.preview ? (
            <View style={{ gap: space.tiny }}>
              <Text tone="secondary" variant="caption">
                {t('preview')}
              </Text>
              <Text>{timeline.preview.text}</Text>
            </View>
          ) : null
        }
      />
      {(history || !following) && (
        <Action
          label={t('latest')}
          icon={ChevronDown}
          onPress={() => {
            setHistory(undefined);
            setFollowing(true);
            list.current?.scrollToEnd();
            void run(() => native.bot(generation, id, 'latest', ''));
          }}
        />
      )}
      {bot.status === 'closed' ? (
        <Text tone="secondary" style={{ padding: space.section }}>
          {t('closed')}
        </Text>
      ) : (
        <Composer
          {...editor}
          generation={generation}
          bot={id}
          control
          placeholder={t('botFollowup')}
          ready={!!live && editor.ready}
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
              <Row title={t('rename')} icon={Pencil} onPress={() => setMode('rename')} />
              <Row title={t('stop')} icon={CircleStop} onPress={() => confirm(false)} />
              <Row title={t('closeBot')} icon={Trash2} destructive onPress={() => confirm(true)} />
            </>
          )}
        </Sheet>
      )}
    </Page>
  );
}

function ProcessBlock({ row }: { row: Extract<BotRow, { kind: 'process' }> }) {
  const [expanded, toggle] = useState(false);
  const { t } = useLanguage();
  const { colors } = useTheme();
  return (
    <View style={{ backgroundColor: colors.raised, borderRadius: radius.medium }}>
      <Row
        title={t('taskProgress')}
        detail={t('stepCount', { count: row.steps.length })}
        icon={ListChecks}
        accessibilityState={{ expanded }}
        onPress={() => toggle(!expanded)}
      />
      {expanded && (
        <View style={{ padding: space.regular, gap: space.small }}>
          {row.steps.map((step, index) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: repeated steps have no ID and are append-only.
            <Text key={step.kind + '-' + index} variant="detail">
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
        </View>
      )}
    </View>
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
