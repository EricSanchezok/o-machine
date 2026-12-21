// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Braces from 'lucide-react-native/icons/braces';
import Puzzle from 'lucide-react-native/icons/puzzle';
import { useState } from 'react';
import { View } from 'react-native';
import type { BotRow, Step } from '../../../bridge/types';
import { ActivityIcon, BotsIcon, ConversationIcon } from '../../../design/glyphs';
import { Action } from '../../../design/primitives/Action';
import { Sheet } from '../../../design/primitives/Sheet';
import { Text } from '../../../design/primitives/Text';
import { space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import { MessageBody } from '../messages/MessageBody';
import { stepDescription } from '../timeline/stepDescriptions';
import type { AnchorDetails } from '../timeline/useConversationList';
import { TimelineDetails } from './TimelineDetails';

const inputLabels = {
  foreground: 'botInputMain',
  other_bot: 'botInputBot',
  other_source: 'botInputOther',
} as const;

export function BotTimelineRow({
  row,
  generation,
  onToggle,
}: {
  row: BotRow;
  generation: string;
  onToggle: AnchorDetails;
}) {
  const { t } = useLanguage();
  if (row.kind === 'process') {
    return (
      <TimelineDetails
        icon={ActivityIcon}
        title={t('taskProgress')}
        detail={t('stepCount', { count: row.steps.length })}
        onToggle={onToggle}
      >
        <ProcessSteps steps={row.steps} />
        {row.interrupted && <Text tone="secondary">{t('interrupted')}</Text>}
      </TimelineDetails>
    );
  }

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
  if (row.origin === 'foreground' || row.origin === 'other_bot') {
    return (
      <TimelineDetails
        icon={row.origin === 'foreground' ? ConversationIcon : BotsIcon}
        title={t('botInstruction')}
        detail={t(inputLabels[row.origin])}
        onToggle={onToggle}
      >
        {body}
      </TimelineDetails>
    );
  }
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

function ProcessSteps({ steps }: { steps: Step[] }) {
  const { t } = useLanguage();
  const [showNames, setShowNames] = useState(false);
  const names = new Map<string, string>();
  const digits = String(steps.length).length;
  const rows = steps.map((step, index) => {
    let event: string | null;
    let label: string;
    let details = '';
    if (step.kind === 'thinking') {
      event = step.event_id;
      label = t('thinking');
    } else {
      event = step.call_event_id ?? step.result_event_id;
      const description = stepDescription(step.name);
      label = description ? t(description) : step.name || t('unnamedStep');
      if (description && step.name) names.set(step.name, label);
      const phase = t(step.phase ?? 'unknownStep');
      details =
        step.elapsed_ms === null
          ? phase
          : [phase, t('durationMs', { time: step.elapsed_ms })].join(' · ');
    }
    const failed = step.kind === 'capability' && step.phase === 'failed';
    return (
      <View
        // biome-ignore lint/suspicious/noArrayIndexKey: several calls may share one event, and live calls have no ID yet.
        key={`${step.kind}-${event ?? 'live'}-${index}`}
        accessible
        accessibilityLabel={details ? [label, details].join(' · ') : label}
        style={{ flexDirection: 'row', gap: space.medium }}
      >
        <Text tone="secondary" variant="detail" style={{ fontVariant: ['tabular-nums'] }}>
          {String(index + 1).padStart(digits, '\u2007')}
        </Text>
        <View style={{ flex: 1, gap: space.hair }}>
          <Text variant="detail">{label}</Text>
          {!!details && (
            <Text variant="caption" tone={failed ? 'danger' : 'secondary'}>
              {details}
            </Text>
          )}
        </View>
      </View>
    );
  });

  return (
    <>
      {rows}
      {names.size > 0 && (
        <Action icon={Braces} label={t('viewToolNames')} onPress={() => setShowNames(true)} />
      )}
      {showNames && (
        <Sheet title={t('toolNames')} dismiss={() => setShowNames(false)}>
          {[...names].map(([name, label]) => (
            <View style={{ gap: space.tiny, paddingVertical: space.small }} key={name}>
              <Text variant="action">{label}</Text>
              <Text variant="code" tone="secondary" selectable>
                {name}
              </Text>
            </View>
          ))}
        </Sheet>
      )}
    </>
  );
}
