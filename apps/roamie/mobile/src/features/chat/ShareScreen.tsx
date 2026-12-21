// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Check from 'lucide-react-native/icons/check';
import Monitor from 'lucide-react-native/icons/monitor';
import Send from 'lucide-react-native/icons/send';
import X from 'lucide-react-native/icons/x';
import { useCallback, useState } from 'react';
import { View } from 'react-native';
import { botDisplayNames } from '../../bridge/botDirectory';
import { native } from '../../bridge/client';
import { useCommand } from '../../bridge/operations';
import type { ActiveHome, Bot, ExternalEntry } from '../../bridge/types';
import { useBotDirectory } from '../../bridge/useBotDirectory';
import { BotsIcon, ConversationIcon } from '../../design/glyphs';
import { Action, Row } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { Overlay } from '../../design/primitives/Overlay';
import { Page } from '../../design/primitives/Page';
import { Sheet } from '../../design/primitives/Sheet';
import { Text } from '../../design/primitives/Text';
import { ToggleRow } from '../../design/primitives/ToggleRow';
import { space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { formatBytes } from '../../i18n/locale';
import { Attachment } from './media/Attachment';

type BotRecipient = { bot: Bot; label: string };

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
  const [target, setTarget] = useState<BotRecipient>();
  const bot = target?.bot ?? null;
  const [original, setOriginal] = useState(false);
  const { run, busy } = useCommand();
  const recipient = target?.label ?? t('main');
  const canSend = machine.control || (!bot && !share.files.length);
  const photos = share.files.some((file) => file.photo);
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

  function confirm() {
    showDialog(t('shareWith', { name: recipient, machine: machine.label }), undefined, [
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
    ]);
  }

  return (
    <Overlay dismiss={busy ? undefined : cancel}>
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
            title={machine.label}
            icon={Monitor}
            detail={t(machine.control ? 'full' : 'limited')}
            disclosure
            disabled={busy}
            onPress={() => setSheet('machine')}
          />
          <Row
            title={recipient}
            icon={bot ? BotsIcon : ConversationIcon}
            disclosure
            disabled={busy}
            onPress={() => setSheet('recipient')}
          />
        </View>
        {!canSend && <Text tone="danger">{t('noControl')}</Text>}
        {!!share.text && <Text selectable>{share.text}</Text>}
        {share.files.map((file) => (
          <Attachment
            key={file.id}
            generation={generation}
            id={file.id}
            kind="local"
            name={file.name}
            mime={file.mime}
            detail={formatBytes(file.bytes, language)}
          />
        ))}
        {photos && (
          <ToggleRow
            title={t('original')}
            checked={original}
            change={setOriginal}
            disabled={busy}
          />
        )}
        {!!share.files.length && (
          <Text variant="detail" tone="secondary">
            {t('shareOriginal')}
          </Text>
        )}
        {sheet === 'machine' && (
          <Sheet title={t('machines')} dismiss={dismiss}>
            {home.machines
              .filter((item) => item.blocked_outbox_count == null)
              .map((item) => (
                <Row
                  key={item.instance_id}
                  title={item.label}
                  detail={t(item.control ? 'full' : 'limited')}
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
              icon={bot ? ConversationIcon : Check}
              onPress={() => {
                setTarget(undefined);
                dismiss();
              }}
            />
            {machine.control && (
              <BotRecipients
                home={home}
                selected={bot?.bot_id}
                choose={(next) => {
                  setTarget(next);
                  dismiss();
                }}
              />
            )}
          </Sheet>
        )}
      </Page>
    </Overlay>
  );
}

function BotRecipients({
  home,
  selected,
  choose,
}: {
  home: ActiveHome;
  selected?: string;
  choose: (target: BotRecipient) => void;
}) {
  const { t } = useLanguage();
  const { bots, hasMore, loadMore, loadingMore, loading, error, refresh } = useBotDirectory(home);
  if (error) return <Action label={t('retry')} onPress={refresh} />;
  if (loading && !bots.length) return <Text tone="secondary">{t('loading')}</Text>;
  const names = botDisplayNames([...home.bots, ...bots], t('main'));
  return (
    <View style={{ gap: space.tiny }}>
      {bots.map((bot) => {
        const label = names.get(bot.bot_id) ?? bot.name;
        return (
          <Row
            key={bot.bot_id}
            title={label}
            icon={selected === bot.bot_id ? Check : BotsIcon}
            onPress={() => choose({ bot, label })}
          />
        );
      })}
      {hasMore && (
        <Action label={t('more')} disabled={loading} busy={loadingMore} onPress={loadMore} />
      )}
    </View>
  );
}
