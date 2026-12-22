// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { Switch, View } from 'react-native';
import { useTheme } from '../Theme';
import { Row } from './Action';

// One accessible switch with a full-row hit target. The native thumb is decorative.
export function ToggleRow({
  title,
  detail,
  disabled,
  checked,
  change,
}: {
  title: string;
  detail?: string;
  disabled?: boolean;
  checked: boolean;
  change: (value: boolean) => void;
}) {
  const { colors } = useTheme();
  return (
    <Row
      title={title}
      detail={detail}
      disabled={disabled}
      accessibilityRole="switch"
      accessibilityState={{ checked }}
      onPress={() => change(!checked)}
      trailing={
        <View
          pointerEvents="none"
          accessibilityElementsHidden
          importantForAccessibility="no-hide-descendants"
        >
          <Switch
            value={checked}
            thumbColor={checked ? colors.liveSurface : colors.secondary}
            trackColor={{ false: colors.divider, true: colors.live }}
            ios_backgroundColor={colors.divider}
          />
        </View>
      }
    />
  );
}
