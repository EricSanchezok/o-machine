// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Check from 'lucide-react-native/icons/check';
import ChevronDown from 'lucide-react-native/icons/chevron-down';
import ChevronUp from 'lucide-react-native/icons/chevron-up';
import CircleAlert from 'lucide-react-native/icons/circle-alert';
import CircleDashed from 'lucide-react-native/icons/circle-dashed';
import Lightbulb from 'lucide-react-native/icons/lightbulb';
import { useState } from 'react';
import { useWindowDimensions, View } from 'react-native';
import Animated, { FadeIn } from 'react-native-reanimated';
import type { Step } from '../../../bridge/types';
import { Action } from '../../../design/primitives/Action';
import { Sheet } from '../../../design/primitives/Sheet';
import { Text } from '../../../design/primitives/Text';
import { useTheme } from '../../../design/Theme';
import { isNarrowColumn, motion, size, space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';
import { type BotProcess, groupSteps, stepLabel } from '../timeline/botConversation';
import { stepDescription } from '../timeline/stepDescriptions';

export function ProcessSheet({ block, dismiss }: { block: BotProcess; dismiss: () => void }) {
  const { t } = useLanguage();
  return (
    <Sheet title={t('taskProgress')} dismiss={dismiss}>
      <View>
        {groupSteps(block.steps).map(({ key, steps }) => (
          <StepGroup key={key} steps={steps} />
        ))}
        {block.interrupted && (
          <Text tone="secondary" style={{ paddingVertical: space.medium }}>
            {t('interrupted')}
          </Text>
        )}
      </View>
    </Sheet>
  );
}

function StepGroup({ steps }: { steps: Step[] }) {
  const { t } = useLanguage();
  const { colors, reduceMotion } = useTheme();
  const { width, fontScale } = useWindowDimensions();
  const stacked = isNarrowColumn(width, fontScale);
  const [expanded, setExpanded] = useState(false);
  const first = steps[0];
  const label = stepLabel(first, t);
  if (first.kind === 'thinking') {
    return (
      <View
        style={{
          flexDirection: 'row',
          gap: space.medium,
          alignItems: 'center',
          paddingVertical: space.medium,
        }}
      >
        <Lightbulb size={size.smallIcon} color={colors.secondary} />
        <Text tone="secondary" variant="detail">
          {label}
        </Text>
      </View>
    );
  }

  const multiple = steps.length > 1;
  const name = stepDescription(first.name) ? first.name : null;
  const title = multiple ? t('repeatedAction', { name: label, count: steps.length }) : label;
  const failed = steps.filter(
    (step) => step.kind === 'capability' && step.phase === 'failed',
  ).length;
  const complete = steps.every((step) => step.kind === 'capability' && step.phase === 'succeeded');
  const status = multiple
    ? failed
      ? t('failedActions', { count: failed })
      : ''
    : t(first.phase ?? 'unknownStep');
  const time =
    !multiple && first.elapsed_ms !== null ? t('durationMs', { time: first.elapsed_ms }) : '';
  const detail = [status, time].filter(Boolean).join(' · ');
  const outcome = complete ? time : detail;
  const Icon = failed ? CircleAlert : complete ? Check : CircleDashed;
  const Chevron = expanded ? ChevronUp : ChevronDown;
  const content = (
    <View
      style={{
        flexDirection: 'row',
        gap: space.medium,
        alignItems: 'center',
        flex: 1,
        minHeight: size.action,
        paddingVertical: space.small,
      }}
    >
      <Icon size={size.smallIcon} color={failed ? colors.danger : colors.secondary} />
      <View
        style={{
          flex: 1,
          flexDirection: stacked ? 'column' : 'row',
          alignItems: stacked ? 'flex-start' : 'center',
          gap: stacked ? space.hair : space.small,
        }}
      >
        <Text
          variant="body"
          selectable={!name && !multiple}
          style={stacked ? undefined : { flex: 1 }}
        >
          {title}
        </Text>
        {!!outcome && (
          <Text
            variant="caption"
            tone={failed ? 'danger' : 'secondary'}
            style={stacked ? undefined : { maxWidth: '42%', textAlign: 'right' }}
          >
            {outcome}
          </Text>
        )}
      </View>
      {(!!name || multiple) && <Chevron size={size.smallIcon} color={colors.secondary} />}
    </View>
  );
  if (!name && !multiple) return <View style={{ flexDirection: 'row' }}>{content}</View>;
  return (
    <View>
      <Action
        testID={name ? 'bot-tool' : undefined}
        label={[title, detail].filter(Boolean).join(', ')}
        accessibilityState={{ expanded }}
        style={{ justifyContent: 'flex-start' }}
        onPress={() => setExpanded(!expanded)}
      >
        {content}
      </Action>
      {expanded && (
        <Animated.View
          entering={reduceMotion ? undefined : FadeIn.duration(motion.fade)}
          style={{
            paddingLeft: size.smallIcon + space.medium,
            gap: space.small,
            paddingBottom: space.medium,
          }}
        >
          {!!name && (
            <Text selectable variant="code" tone="secondary">
              {name}
            </Text>
          )}
          {multiple &&
            steps.map((step, index) => {
              if (step.kind !== 'capability') return null;
              const elapsed =
                step.elapsed_ms === null ? '' : t('durationMs', { time: step.elapsed_ms });
              return (
                <Text
                  // biome-ignore lint/suspicious/noArrayIndexKey: parallel calls may share an event ID.
                  key={index}
                  variant="detail"
                  tone={step.phase === 'failed' ? 'danger' : 'secondary'}
                >
                  {[index + 1, t(step.phase ?? 'unknownStep'), elapsed].filter(Boolean).join(' · ')}
                </Text>
              );
            })}
        </Animated.View>
      )}
    </View>
  );
}
