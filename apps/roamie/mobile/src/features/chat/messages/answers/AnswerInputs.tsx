// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import {
  type AnswerField,
  fieldValue,
  type Interaction,
  type Slider,
  sliderValue,
} from '@o-machine/interactive-answers';
import Minus from 'lucide-react-native/icons/minus';
import Plus from 'lucide-react-native/icons/plus';
import { useEffect, useRef, useState } from 'react';
import { View } from 'react-native';
import { GestureDetector } from 'react-native-gesture-handler';
import { Action } from '../../../../design/primitives/Action';
import { Field } from '../../../../design/primitives/Field';
import { Text } from '../../../../design/primitives/Text';
import { useTheme } from '../../../../design/Theme';
import { radius, size, space } from '../../../../design/tokens';
import { useLanguage } from '../../../../i18n/Language';
import { horizontalScrub } from './horizontalScrub';

type Update = (event: Interaction) => void;

export function AnswerInput({
  field,
  disabled,
  update,
}: {
  field: AnswerField;
  disabled: boolean;
  update: Update;
}) {
  const { t } = useLanguage();
  const { colors } = useTheme();
  const [editing, setEditing] = useState<string>();
  const text = editing ?? String(field.value);
  function change(next: string) {
    if (disabled) return;
    setEditing(next);
    const value = fieldValue(field, next);
    if (value !== undefined) update({ type: 'change', id: field.id, value });
  }
  return (
    <View style={{ gap: space.tiny }}>
      <Text variant="detail" tone="secondary">
        {field.label}
      </Text>
      <Field
        editable={!disabled}
        accessibilityState={{ disabled }}
        label={field.label}
        placeholder={t(field.type === 'NumberInput' ? 'answerNumber' : 'answerText')}
        value={text}
        maxLength={field.type === 'NumberInput' ? 28 : 512}
        keyboardType={field.type === 'NumberInput' ? 'numbers-and-punctuation' : 'default'}
        autoComplete="off"
        autoCorrect={false}
        onChangeText={change}
        onBlur={() => setEditing(undefined)}
        style={{ backgroundColor: colors.canvas }}
      />
      {fieldValue(field, text) === undefined && (
        <Text variant="caption" tone="danger">
          {t('answerRange')}
        </Text>
      )}
    </View>
  );
}

// Keep the entire thumb touchable, including the half beyond each end of the track.
const thumbRadius = space.wide / 2;

export function AnswerSlider({
  slider,
  disabled,
  update,
  busy,
}: {
  slider: Slider;
  disabled: boolean;
  update: Update;
  busy: boolean;
}) {
  const { t } = useLanguage();
  const { colors } = useTheme();
  const trackWidth = useRef(0);
  const lastValue = useRef(slider.value);
  const [value, setValue] = useState(slider.value);
  const { label, min, max, step, id } = slider;
  useEffect(() => {
    if (busy && !disabled) return;
    lastValue.current = slider.value;
    setValue(slider.value);
  }, [slider.value, busy, disabled]);

  function change(fraction: number) {
    if (disabled) return;
    const next = sliderValue(slider, fraction);
    if (next === lastValue.current) return;
    lastValue.current = next;
    setValue(next);
    update({ type: 'change', id, value: next });
  }
  function move(x: number) {
    if (trackWidth.current > 0) change((x - thumbRadius) / trackWidth.current);
  }
  function adjust(direction: number) {
    change((lastValue.current + direction * step - min) / (max - min));
  }
  const progress = `${((value - min) / (max - min)) * 100}%` as const;
  return (
    <View style={{ gap: space.tiny }}>
      <View style={{ flexDirection: 'row', justifyContent: 'space-between', gap: space.medium }}>
        <Text variant="detail" tone="secondary" style={{ flexShrink: 1 }}>
          {label}
        </Text>
        <Text variant="action" tone="live" style={{ fontVariant: ['tabular-nums'] }}>
          {String(value)}
        </Text>
      </View>
      <View style={{ flexDirection: 'row', alignItems: 'center', gap: space.tiny }}>
        <Action
          label={t('answerDecrease', { name: label })}
          iconOnly
          icon={Minus}
          tone="subtle"
          disabled={disabled || value <= min}
          onPress={() => adjust(-1)}
        />
        <GestureDetector gesture={horizontalScrub(move, !disabled)}>
          <View
            accessible
            accessibilityRole="adjustable"
            accessibilityState={{ disabled }}
            accessibilityLabel={label}
            accessibilityValue={{ min, max, now: value }}
            accessibilityActions={disabled ? [] : [{ name: 'increment' }, { name: 'decrement' }]}
            onAccessibilityAction={({ nativeEvent }) => {
              if (nativeEvent.actionName === 'increment') adjust(1);
              if (nativeEvent.actionName === 'decrement') adjust(-1);
            }}
            style={{
              height: size.action,
              flex: 1,
              justifyContent: 'center',
              paddingHorizontal: thumbRadius,
            }}
          >
            <View
              pointerEvents="none"
              onLayout={(e) => {
                trackWidth.current = e.nativeEvent.layout.width;
              }}
              style={{
                height: space.snug,
                borderRadius: radius.round,
                backgroundColor: colors.divider,
                justifyContent: 'center',
              }}
            >
              <View
                style={{
                  height: '100%',
                  width: progress,
                  borderRadius: radius.round,
                  backgroundColor: colors.live,
                }}
              />
              <View
                style={{
                  position: 'absolute',
                  left: progress,
                  transform: [{ translateX: -thumbRadius }],
                  height: space.wide,
                  width: space.wide,
                  borderRadius: radius.round,
                  backgroundColor: colors.live,
                }}
              />
            </View>
          </View>
        </GestureDetector>
        <Action
          label={t('answerIncrease', { name: label })}
          iconOnly
          icon={Plus}
          tone="subtle"
          disabled={disabled || value >= max}
          onPress={() => adjust(1)}
        />
      </View>
    </View>
  );
}
