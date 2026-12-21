// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Check from 'lucide-react-native/icons/check';
import Circle from 'lucide-react-native/icons/circle';
import CircleCheck from 'lucide-react-native/icons/circle-check';
import CircleAlert from 'lucide-react-native/icons/circle-exclamation-point';
import { useCallback, useState } from 'react';
import { View } from 'react-native';
import { service } from '../../bridge/client';
import { useResource } from '../../bridge/operations';
import type { TodoItem, TodoList, TodoStatus } from '../../bridge/services';
import { Action, Row } from '../../design/primitives/Action';
import { Field } from '../../design/primitives/Field';
import { Group } from '../../design/primitives/Page';
import { Sheet } from '../../design/primitives/Sheet';
import { Text } from '../../design/primitives/Text';
import { space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { PageControls, ServicePage, type ServiceProps, usePageCursor } from './ServicePage';

const labels = {
  pending: 'todoPending',
  in_progress: 'todoActive',
  blocked: 'todoBlocked',
  done: 'todoDone',
  skipped: 'todoSkipped',
} as const;
const listLabels = {
  active: 'listActive',
  paused: 'listPaused',
  completed: 'listCompleted',
} as const;
type Selection = { list: TodoList; item: TodoItem };

export function TodoScreen({
  generation,
  target,
  back,
  botNames,
}: ServiceProps & { botNames: ReadonlyMap<string, string> }) {
  const { t } = useLanguage();
  const { namespace } = target;
  const [selection, setSelection] = useState<Selection>();
  const page = usePageCursor();
  const source = useResource(
    useCallback(
      () => service(generation, namespace, 'list_todos', { cursor: page.cursor }),
      [generation, namespace, page.cursor],
    ),
  );
  const editable = target.actions.includes('update');
  return (
    <>
      <ServicePage
        title={t('todo')}
        instance={namespace}
        source={source}
        back={back}
        empty={!source.value?.lists.length && !page.cursor}
      >
        {source.value?.lists.map((list) => {
          const bot = botNames.get(list.bot_id) ?? list.bot_id;
          return (
            <Group key={list.bot_id} title={list.goal ?? t('todoGoal', { bot })}>
              <View style={{ padding: space.regular, gap: space.tiny }}>
                <Text variant="action">{t('todoCount', list.progress)}</Text>
                <Text tone="secondary" variant="caption">
                  {[list.goal && bot, t(listLabels[list.state])].filter(Boolean).join(' · ')}
                </Text>
              </View>
              {list.items.map((item) => (
                <Row
                  key={item.id}
                  title={item.title}
                  detail={[t(labels[item.status]), item.note].filter(Boolean).join(' · ')}
                  icon={
                    item.status === 'done'
                      ? CircleCheck
                      : item.status === 'blocked'
                        ? CircleAlert
                        : Circle
                  }
                  onPress={editable ? () => setSelection({ list, item }) : undefined}
                />
              ))}
            </Group>
          );
        })}
        <PageControls page={page} next={source.value?.next_cursor ?? null} />
      </ServicePage>
      {selection && (
        <EditTodo
          key={selection.list.revision}
          selection={selection}
          reload={setSelection}
          loading={source.loading}
          retryRead={source.refresh}
          lists={source.value?.lists}
          dismiss={() => setSelection(undefined)}
          save={async (edit) => {
            try {
              await service(generation, namespace, 'update_todo', {
                bot_id: selection.list.bot_id,
                revision: selection.list.revision,
                edit,
              });
            } finally {
              source.refresh();
            }
          }}
        />
      )}
    </>
  );
}

function EditTodo({
  selection: { item, list },
  lists,
  reload,
  loading,
  retryRead,
  save,
  dismiss,
}: {
  selection: Selection;
  lists?: TodoList[];
  reload: (current: Selection) => void;
  loading: boolean;
  retryRead: () => void;
  save: (edit: { id: number; title: string; note: string; status: TodoStatus }) => Promise<void>;
  dismiss: () => void;
}) {
  const { t } = useLanguage();
  const [title, setTitle] = useState(item.title);
  const [note, setNote] = useState(item.note ?? '');
  const [status, setStatus] = useState(item.status);
  const [saving, setSaving] = useState(false);
  const [failed, setFailed] = useState(false);
  const current = lists?.find((entry) => entry.bot_id === list.bot_id);
  const saved = current?.items.find((entry) => entry.id === item.id);
  const matches = (value: TodoItem) =>
    title === value.title && note === (value.note ?? '') && status === value.status;
  const recovered = saved && matches(saved);
  const changed = list.revision !== current?.revision;
  const canEdit = !saving && (!failed || (!loading && !!saved && !changed));
  async function submit() {
    if (!canEdit || !title.trim() || matches(item)) return;
    setFailed(false);
    setSaving(true);
    try {
      await save({ id: item.id, title, note, status });
      dismiss();
    } catch {
      setFailed(true);
    } finally {
      setSaving(false);
    }
  }
  return (
    <Sheet title={t('todoEdit')} dismiss={saving ? undefined : dismiss}>
      <Field
        label={t('todoTitle')}
        editable={!saving}
        value={title}
        onChangeText={setTitle}
        maxLength={160}
      />
      <Field
        label={t('todoNote')}
        editable={!saving}
        value={note}
        onChangeText={setNote}
        maxLength={400}
      />
      {(Object.keys(labels) as TodoStatus[]).map((value) => (
        <Row
          key={value}
          title={t(labels[value])}
          icon={status === value ? Check : Circle}
          accessibilityRole="radio"
          accessibilityState={{ checked: status === value }}
          disabled={saving}
          onPress={() => setStatus(value)}
        />
      ))}
      {failed && !loading && (
        <Text accessibilityLiveRegion="polite" tone={recovered ? 'ink' : 'danger'}>
          {t(
            !lists
              ? 'unknownOutcome'
              : !saved
                ? 'todoMissing'
                : recovered
                  ? 'todoUpdated'
                  : changed
                    ? 'todoChanged'
                    : 'actionFailed',
          )}
        </Text>
      )}
      {failed && (loading || !lists) ? (
        <Action label={t('refresh')} tone="primary" busy={loading} onPress={retryRead} />
      ) : failed && changed ? (
        <Action
          label={t(recovered || !saved ? 'close' : 'todoReload')}
          tone="primary"
          onPress={() => {
            if (recovered || !current || !saved) dismiss();
            else reload({ list: current, item: saved });
          }}
        />
      ) : (
        <Action
          label={t('save')}
          tone="primary"
          busy={saving}
          disabled={!title.trim() || matches(item)}
          onPress={submit}
        />
      )}
    </Sheet>
  );
}
