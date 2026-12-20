// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Activity from 'lucide-react-native/icons/activity';
import CircleStop from 'lucide-react-native/icons/circle-stop';
import MessageCircle from 'lucide-react-native/icons/message-circle';
import { request } from '../../bridge/client';
import { useCommand } from '../../bridge/operations';
import { Action } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { Text } from '../../design/primitives/Text';
import { useLanguage } from '../../i18n/Language';
import { TimelineDetails } from './TimelineDetails';
import type { TurnPlacement } from './turns';
import type { AnchorDetails } from './useConversationList';

type Props = {
  generation: string;
  placement: TurnPlacement;
  onToggle?: AnchorDetails;
  showMessage?: (eventId: string) => void;
};

export function TurnDetails({ generation, placement, onToggle, showMessage }: Props) {
  const { turn, anchor, canStop } = placement;
  const { t } = useLanguage();
  const showDialog = useDialog();
  const { run, busy } = useCommand();
  const event = anchor ?? turn.trigger_event_ids.at(-1);
  const count = turn.steps.length;

  function summary() {
    if (turn.failed) return t('failed');
    if (turn.has_other_triggers) return t('sharedTurn');
    if (turn.steps_truncated) return t('visibleStepCount', { count });
    return count ? t('stepCount', { count }) : t('running');
  }

  function confirmStop() {
    showDialog(t('stopTurn', { id: turn.turn_id }), t('stopWarning'), [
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
      icon={Activity}
      title={t('turn', { id: turn.turn_id })}
      detail={summary()}
      onToggle={onToggle}
    >
      {turn.has_other_triggers ? (
        <Text tone="secondary" variant="detail">
          {t('sharedTurnNotice')}
        </Text>
      ) : (
        <>
          {turn.steps.map((step, index) => (
            // biome-ignore lint/suspicious/noArrayIndexKey: positions stay stable within the current execution attempt.
            <Text key={index} variant="detail">
              {t('stepPhase', { number: index + 1, phase: t(step) })}
            </Text>
          ))}
          {turn.steps_truncated && (
            <Text tone="secondary" variant="detail">
              {t('partialSteps')}
            </Text>
          )}
          {!count && !turn.steps_truncated && (
            <Text tone="secondary" variant="detail">
              {t('noReportedSteps')}
            </Text>
          )}
        </>
      )}
      {event && showMessage && (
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
