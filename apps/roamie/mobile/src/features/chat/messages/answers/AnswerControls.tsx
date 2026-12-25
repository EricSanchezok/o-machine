// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { type Choice, type Interaction, usesSegments } from '@o-machine/interactive-answers';
import Check from 'lucide-react-native/icons/check';
import ChevronDown from 'lucide-react-native/icons/chevron-down';
import { type ReactNode, useState } from 'react';
import { View } from 'react-native';
import Animated, { FadeIn, LinearTransition } from 'react-native-reanimated';
import { Action } from '../../../../design/primitives/Action';
import { Sheet } from '../../../../design/primitives/Sheet';
import { Text } from '../../../../design/primitives/Text';
import { useTheme } from '../../../../design/Theme';
import { motion, radius, size, space } from '../../../../design/tokens';

type PickerOption = { value: string; label: string };
export function Picker({
  label,
  options,
  disabled = false,
  value,
  choose,
}: {
  label: string;
  options: PickerOption[];
  disabled?: boolean;
  value: string;
  choose: (id: string) => void;
}) {
  const { colors } = useTheme();
  const [open, setOpen] = useState(false);
  const current = options.find((option) => option.value === value)?.label ?? label;
  return (
    <>
      <Action
        label={label}
        disabled={disabled}
        accessibilityValue={{ text: current }}
        accessibilityState={{ expanded: open }}
        style={{
          alignSelf: 'center',
          maxWidth: '100%',
          gap: space.tiny,
          paddingHorizontal: space.small,
        }}
        onPress={() => setOpen(true)}
      >
        <Text variant="row" style={{ flexShrink: 1 }}>
          {current}
        </Text>
        <ChevronDown size={size.smallIcon} color={colors.secondary} />
      </Action>
      {!disabled && open && (
        <Sheet title={label} dismiss={() => setOpen(false)}>
          {options.map((option) => (
            <Action
              key={option.value}
              label={option.label}
              style={{
                paddingVertical: space.medium,
                justifyContent: 'space-between',
                borderRadius: radius.small,
              }}
              accessibilityState={{ selected: option.value === value }}
              onPress={() => {
                setOpen(false);
                if (option.value !== value) choose(option.value);
              }}
            >
              <Text variant="row" style={{ flexShrink: 1 }}>
                {option.label}
              </Text>
              {option.value === value && <Check color={colors.live} size={size.smallIcon} />}
            </Action>
          ))}
        </Sheet>
      )}
    </>
  );
}

export function AnswerChoice({
  choice,
  disabled,
  compact,
  update,
}: {
  choice: Choice;
  disabled: boolean;
  compact: boolean;
  update: (event: Interaction) => void;
}) {
  const { colors, reduceMotion } = useTheme();
  const choose = (value: string) => update({ type: 'change', id: choice.id, value });
  const segmented = usesSegments(choice, compact);
  const segmentWidth = 100 / choice.options.length;
  return (
    <View
      style={
        segmented
          ? { gap: space.tiny }
          : {
              flexDirection: 'row',
              alignItems: 'center',
              justifyContent: 'space-between',
              flexWrap: 'wrap',
              columnGap: space.small,
            }
      }
    >
      <Text variant="detail" tone="secondary" style={{ flexShrink: 1 }}>
        {choice.label}
      </Text>
      {segmented ? (
        <View
          accessibilityRole="radiogroup"
          accessibilityLabel={choice.label}
          style={{
            flexDirection: 'row',
            backgroundColor: colors.incoming,
            borderRadius: radius.medium,
          }}
        >
          <Animated.View
            pointerEvents="none"
            layout={reduceMotion ? undefined : LinearTransition.duration(motion.settle)}
            style={{
              position: 'absolute',
              top: 0,
              bottom: 0,
              left: `${choice.options.indexOf(choice.value) * segmentWidth}%`,
              width: `${segmentWidth}%`,
              padding: space.tiny,
            }}
          >
            <View
              style={{ flex: 1, borderRadius: radius.small, backgroundColor: colors.surface }}
            />
          </Animated.View>
          {choice.options.map((value) => {
            const active = value === choice.value;
            return (
              <Action
                key={value}
                disabled={disabled}
                accessibilityRole="radio"
                label={value}
                accessibilityState={{ checked: active }}
                style={{ flex: 1, borderRadius: radius.medium, padding: space.small }}
                onPress={() => {
                  if (!active) choose(value);
                }}
              >
                <Text
                  variant={active ? 'action' : 'row'}
                  tone={active ? 'ink' : 'secondary'}
                  style={{ textAlign: 'center', flexShrink: 1 }}
                >
                  {value}
                </Text>
              </Action>
            );
          })}
        </View>
      ) : (
        <Picker
          disabled={disabled}
          label={choice.label}
          value={choice.value}
          choose={choose}
          options={choice.options.map((value) => ({ value, label: value }))}
        />
      )}
    </View>
  );
}

export function Disclosure({
  title,
  expanded,
  toggle,
}: {
  title: string;
  expanded: boolean;
  toggle: () => void;
}) {
  const { colors } = useTheme();
  return (
    <Action
      label={title}
      accessibilityState={{ expanded }}
      onPress={toggle}
      tone="subtle"
      style={{
        alignSelf: 'flex-start',
        gap: space.tiny,
        maxWidth: '100%',
        borderRadius: radius.small,
      }}
    >
      <Text variant="detail" tone="secondary" style={{ flexShrink: 1 }}>
        {title}
      </Text>
      <ChevronDown
        size={size.smallIcon}
        color={colors.secondary}
        style={{ transform: [{ rotate: expanded ? '180deg' : '0deg' }] }}
      />
    </Action>
  );
}

export function Details({ title, children }: { title: string; children: ReactNode }) {
  const [expanded, setExpanded] = useState(false);
  const { reduceMotion } = useTheme();
  return (
    <View>
      <Disclosure title={title} expanded={expanded} toggle={() => setExpanded(!expanded)} />
      {expanded && (
        <Animated.View entering={reduceMotion ? undefined : FadeIn.duration(motion.fade)}>
          {children}
        </Animated.View>
      )}
    </View>
  );
}
