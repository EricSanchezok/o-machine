// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import AudioLines from 'lucide-react-native/icons/audio-lines';
import Bot from 'lucide-react-native/icons/bot';
import Check from 'lucide-react-native/icons/check';
import MessagesSquare from 'lucide-react-native/icons/messages-square';
import RefreshCw from 'lucide-react-native/icons/refresh-cw';
import { useCallback, useState } from 'react';
import { ActivityIndicator, View } from 'react-native';
import { request } from '../../bridge/client';
import { failureTitle } from '../../bridge/failure';
import { useCommand, useResource } from '../../bridge/operations';
import type { ActiveHome, ModelSettings, ModelSlot } from '../../bridge/types';
import { Action, Row } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { Field } from '../../design/primitives/Field';
import { Group, Page, Sheet } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';

type Change = { slot: ModelSlot; target: string | null };
type ScreenProps = { home: ActiveHome; back: () => void; speech: () => void };

export function MachineSettings({ home, back, speech }: ScreenProps) {
  const { t } = useLanguage();
  const showDialog = useDialog();
  const { generation } = home.session;
  const source = useResource(
    useCallback(() => request(generation, 'model_settings'), [generation]),
  );
  const settings = source.value;
  const { busy, run } = useCommand();
  const [picker, setPicker] = useState<ModelSlot>();
  const [pending, setPending] = useState<Change>();
  const [notice, setNotice] = useState<'saved' | 'changed' | 'unknownOutcome'>();
  const field = (slot: ModelSlot) => t(slot === 'default' ? 'defaultModel' : 'botModel');
  const name = home.machine.label;
  function confirm(current: ModelSettings, change: Change) {
    const { slot, target } = change;
    const expected = slot === 'default' ? current.default_model : current.bot_model;
    showDialog(
      t('shared'),
      t('saveChange', {
        field: field(slot),
        name,
        before: expected ?? t('inherited'),
        after: target ?? t('inherited'),
      }),
      [
        { text: t('cancel'), style: 'cancel' },
        {
          text: t('save'),
          onPress: () =>
            run(async () => {
              try {
                const result = await request(generation, 'change_model', {
                  slot,
                  expected,
                  target,
                });
                if (result.confirmed) setPending(undefined);
                setNotice(result.confirmed ? 'saved' : 'changed');
              } catch {
                setNotice('unknownOutcome');
              } finally {
                source.refresh();
              }
            }),
        },
      ],
    );
  }
  const before = pending?.slot === 'default' ? settings?.default_model : settings?.bot_model;
  const valid =
    pending?.target == null ||
    !!settings?.choices.model_ids.includes(pending.target) ||
    !!settings?.choices.route_aliases.includes(pending.target);
  return (
    <Page
      title={t('machineSettings')}
      back={back}
      action={
        <Action
          label={t('refresh')}
          iconOnly
          icon={RefreshCw}
          onPress={source.refresh}
          disabled={busy}
        />
      }
    >
      <Text variant="detail" tone="secondary">
        {t('configImpact', { name })}
      </Text>
      {source.loading && <ActivityIndicator accessibilityLabel={t('loading')} />}
      {!!source.error && <Text tone="danger">{t(failureTitle(source.error))}</Text>}
      {settings && (
        <Group>
          <Row
            icon={MessagesSquare}
            title={field('default')}
            detail={settings.default_model}
            onPress={() => setPicker('default')}
            disabled={busy}
          />
          <Row
            icon={Bot}
            title={field('bot')}
            detail={settings.bot_model ?? t('inheritModel', { model: settings.default_model })}
            onPress={() => setPicker('bot')}
            disabled={busy}
          />
        </Group>
      )}
      {notice && (
        <Text accessibilityLiveRegion="polite" tone={notice === 'saved' ? 'live' : 'danger'}>
          {t(notice)}
        </Text>
      )}
      {settings && pending && pending.target !== before && (
        <View style={{ gap: space.small }}>
          <Text variant="action">{field(pending.slot)}</Text>
          <Text>
            {t('modelChange', {
              before: before ?? t('inherited'),
              after: pending.target ?? t('inherited'),
            })}
          </Text>
          {!valid && <Text tone="danger">{t('modelMissing')}</Text>}
          <Action
            tone="primary"
            label={t('save')}
            onPress={() => confirm(settings, pending)}
            disabled={!valid || !!source.error || source.loading}
            busy={busy}
          />
          <Action
            label={t('cancel')}
            onPress={() => {
              setPending(undefined);
              setNotice(undefined);
            }}
            disabled={busy}
          />
        </View>
      )}
      <Group>
        <Row icon={AudioLines} title={t('voice')} detail={t('shared')} onPress={speech} />
      </Group>
      {picker && settings && (
        <ModelPicker
          slot={picker}
          settings={settings}
          dismiss={() => setPicker(undefined)}
          choose={(target) => {
            setPending({ slot: picker, target });
            setNotice(undefined);
            setPicker(undefined);
          }}
        />
      )}
    </Page>
  );
}

function ModelPicker({
  slot,
  settings,
  choose,
  dismiss,
}: {
  slot: ModelSlot;
  settings: ModelSettings;
  choose: (model: string | null) => void;
  dismiss: () => void;
}) {
  const { t } = useLanguage();
  const [query, setQuery] = useState('');
  const [limit, setLimit] = useState(24);
  const current = slot === 'default' ? settings.default_model : settings.bot_model;
  const matches = (value: string) => value.toLowerCase().includes(query.trim().toLowerCase());
  const routes = settings.choices.route_aliases.filter(matches);
  const models = settings.choices.model_ids.filter(matches);
  function option(model: string | null) {
    return (
      <Row
        key={model ?? 'inherit'}
        title={model ?? t('inheritModel', { model: settings.default_model })}
        icon={current === model ? Check : undefined}
        accessibilityState={{ selected: current === model }}
        onPress={() => choose(model)}
      />
    );
  }
  return (
    <Sheet title={t('chooseModel')} dismiss={dismiss}>
      <Field
        label={t('searchModels')}
        value={query}
        autoCapitalize="none"
        autoCorrect={false}
        onChangeText={(value) => {
          setQuery(value);
          setLimit(24);
        }}
      />
      {slot === 'bot' && option(null)}
      {!!routes.length && <Group title={t('modelRoutes')}>{routes.map(option)}</Group>}
      {!!models.length && (
        <Group title={t('modelChoices')}>{models.slice(0, limit).map(option)}</Group>
      )}
      {models.length > limit && <Action label={t('more')} onPress={() => setLimit(limit + 24)} />}
      {!models.length && !routes.length && <Text tone="secondary">{t('empty')}</Text>}
    </Sheet>
  );
}
