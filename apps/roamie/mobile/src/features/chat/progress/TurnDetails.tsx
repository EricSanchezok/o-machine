// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import CircleStop from 'lucide-react-native/icons/circle-stop';
import MessageCircle from 'lucide-react-native/icons/message-circle';
import { request } from '../../../bridge/client';
import { useCommand } from '../../../bridge/operations';
import { ActivityIcon } from '../../../design/glyphs';
import { Action } from '../../../design/primitives/Action';
import { useDialog } from '../../../design/primitives/Dialog';
import { Text } from '../../../design/primitives/Text';
import { useLanguage } from '../../../i18n/Language';
import { replyProgress, type TurnPlacement } from '../timeline/turns';
import { TimelineDetails } from './TimelineDetails';

type Props = {
  generation: string;
  placement: TurnPlacement;
  message?: string;
  showMessage: (eventId: string) => void;
};

export function TurnDetails({ generation, placement, message, showMessage }: Props) {
  const { turn, anchor, canStop } = placement;
  const { t } = useLanguage();
  const showDialog = useDialog();
  const { run, busy } = useCommand();
  const event = anchor ?? turn.trigger_event_ids.at(-1);
  const failures = turn.steps.filter((phase) => phase === 'failed').length;

  function confirmStop() {
    showDialog(t('stopReply'), t('stopWarning'), [
      { text: t('cancel'), style: 'cancel' },
      {
        text: t('stop'),
        style: 'destructive',
        onPress: () => run(() => request(generation, 'cancel_turn', { turn_id: turn.turn_id })),
      },
    ]);
  }

  return (
    <TimelineDetails
      icon={ActivityIcon}
      title={message ?? t('main')}
      detail={t(replyProgress(turn))}
    >
      {turn.has_other_triggers ? (
        <Text tone="secondary" variant="detail">
          {t('sharedTurnNotice')}
        </Text>
      ) : failures && !turn.failed ? (
        <Text tone="secondary" variant="detail">
          {turn.steps_truncated ? t('someStepsFailed') : t('failedActions', { count: failures })}
        </Text>
      ) : null}
      {event && (
        <Action label={t('viewInput')} icon={MessageCircle} onPress={() => showMessage(event)} />
      )}
      {canStop && (
        <Action
          icon={CircleStop}
          tone="danger"
          busy={busy}
          label={t('stop')}
          onPress={confirmStop}
        />
      )}
    </TimelineDetails>
  );
}
