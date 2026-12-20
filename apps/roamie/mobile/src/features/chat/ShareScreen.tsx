// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { Check, MessagesSquare, Monitor, Send, X } from 'lucide-react-native';
import { useCallback, useEffect, useState } from 'react';
import { BackHandler, View } from 'react-native';
import { native, request } from '../../bridge/client';
import { useCommand, useResource } from '../../bridge/operations';
import type { ActiveHome, Bot, BotCursor, ExternalEntry } from '../../bridge/types';
import { Attachment } from '../../design/media/Attachments';
import { Action, Row } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { Page, Sheet } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { formatBytes } from '../../i18n/locale';

interface ShareProps {
  home: ActiveHome;
  share: Extract<ExternalEntry, { kind: 'share' }>;
  close: (sent?: Bot | null) => void;
}

export function ShareScreen({ home, share, close }: ShareProps) {
  const { t, language } = useLanguage();
  const showDialog = useDialog();
  const {
    machine,
    session: { generation },
  } = home;
  const [sheet, setSheet] = useState<'machine' | 'recipient'>();
  const [bot, setBot] = useState<Bot | null>(null);
  const [original, setOriginal] = useState(false);
  const { run, busy } = useCommand();
  const recipient = bot?.name ?? t('main');
  const canSend = machine.control || (!bot && !share.files.length);
  const photos = share.files.some((file) => ['image/jpeg', 'image/png'].includes(file.mime));
  const dismiss = useCallback(() => setSheet(undefined), []);

  const cancel = useCallback(
    () =>
      run(async () => {
        try {
          await native.resolveShare(share.id, null, null, false);
        } finally {
          close();
        }
      }),
    [run, share.id, close],
  );
  useEffect(() => {
    const subscription = BackHandler.addEventListener('hardwareBackPress', () => {
      if (sheet) dismiss();
      else void cancel();
      return true;
    });
    return () => subscription.remove();
  }, [sheet, cancel, dismiss]);

  function confirm() {
    showDialog(
      t('shareWith', { name: recipient, machine: machine.display_name }),
      machine.machine_id,
      [
        { text: t('cancel'), style: 'cancel' },
        {
          text: t('send'),
          onPress: () =>
            run(async () => {
              try {
                await native.resolveShare(share.id, generation, bot?.bot_id ?? null, original);
                close(bot);
              } catch {
                close();
                showDialog(t('shareFailed'));
              }
            }),
        },
      ],
    );
  }

  return (
    <Page
      title={t('sharedItems')}
      action={<Action iconOnly icon={X} label={t('cancel')} onPress={cancel} disabled={busy} />}
      footer={
        <Action
          label={t('sendTo', { name: recipient })}
          icon={Send}
          tone="primary"
          disabled={!canSend}
          busy={busy}
          onPress={confirm}
        />
      }
    >
      <Text variant="detail" tone="secondary">
        {t('shareDraftNote')}
      </Text>
      <View>
        <Row
          title={machine.display_name}
          icon={Monitor}
          detail={machine.machine_id}
          onPress={() => setSheet('machine')}
        />
        <Row
          title={recipient}
          icon={MessagesSquare}
          detail={bot?.bot_id}
          onPress={() => setSheet('recipient')}
        />
      </View>
      {!canSend && <Text tone="danger">{t('noControl')}</Text>}
      {!!share.text && <Text selectable>{share.text}</Text>}
      {share.files.map((file) => (
        <Attachment
          key={file.id}
          name={file.name}
          mime={file.mime}
          detail={formatBytes(file.bytes, language)}
          open={() =>
            run(() => native.openFile(generation, 'local', file.id, file.mime, file.name))
          }
        />
      ))}
      {photos && (
        <Action
          accessibilityRole="switch"
          accessibilityState={{ checked: original }}
          label={t(original ? 'original' : 'optimized')}
          onPress={() => setOriginal(!original)}
        />
      )}
      {share.files.some((file) => original || !['image/jpeg', 'image/png'].includes(file.mime)) && (
        <Text variant="detail" tone="secondary">
          {t('shareOriginal')}
        </Text>
      )}
      {sheet === 'machine' && (
        <Sheet title={t('machines')} dismiss={dismiss}>
          {home.machines.map((item) => (
            <Row
              key={item.instance_id}
              title={item.display_name}
              detail={item.machine_id}
              icon={item.instance_id === home.active ? Check : Monitor}
              onPress={() => {
                dismiss();
                if (item.instance_id !== home.active)
                  void run(() => native.activate(item.instance_id));
              }}
            />
          ))}
        </Sheet>
      )}
      {sheet === 'recipient' && (
        <Sheet title={t('chooseDestination')} dismiss={dismiss}>
          <Row
            title={t('main')}
            icon={MessagesSquare}
            onPress={() => {
              setBot(null);
              dismiss();
            }}
          />
          {machine.control && (
            <BotRecipients
              generation={generation}
              choose={(next) => {
                setBot(next);
                dismiss();
              }}
            />
          )}
        </Sheet>
      )}
    </Page>
  );
}

function BotRecipients({ generation, choose }: { generation: string; choose: (bot: Bot) => void }) {
  const { t } = useLanguage();
  const [cursor, setCursor] = useState<BotCursor | null>(null);
  const bots = useResource(
    useCallback(
      () => request(generation, 'bots', { cursor, closed: false, search: null }),
      [generation, cursor],
    ),
  );
  if (bots.loading) return <Text tone="secondary">{t('loading')}</Text>;
  if (!bots.value) return <Action label={t('retry')} onPress={bots.refresh} />;
  const page = bots.value;
  return (
    <View style={{ gap: space.tiny }}>
      {page.items.map((bot) => (
        <Row key={bot.bot_id} title={bot.name} detail={bot.bot_id} onPress={() => choose(bot)} />
      ))}
      {page.cursor && <Action label={t('more')} onPress={() => setCursor(page.cursor)} />}
      {cursor && <Action label={t('refresh')} onPress={() => setCursor(null)} />}
    </View>
  );
}
