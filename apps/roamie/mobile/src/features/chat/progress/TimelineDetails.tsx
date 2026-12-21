// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ChevronDown from 'lucide-react-native/icons/chevron-down';
import ChevronUp from 'lucide-react-native/icons/chevron-up';
import { type ReactNode, useState } from 'react';
import { View } from 'react-native';
import Animated, { FadeIn } from 'react-native-reanimated';
import type { Glyph } from '../../../design/glyphs';
import { Row } from '../../../design/primitives/Action';
import { useTheme } from '../../../design/Theme';
import { motion, radius, size, space } from '../../../design/tokens';

export function TimelineDetails({
  icon: Icon,
  title,
  detail,
  children,
}: {
  icon: Glyph;
  title: string;
  detail?: string;
  children: ReactNode;
}) {
  const [expanded, setExpanded] = useState(false);
  const { colors, reduceMotion } = useTheme();
  const Indicator = expanded ? ChevronUp : ChevronDown;
  return (
    <View style={{ backgroundColor: colors.incoming, borderRadius: radius.bubble }}>
      <Row
        icon={Icon}
        title={title}
        titleLines={2}
        detail={detail}
        trailing={<Indicator size={size.smallIcon} color={colors.secondary} />}
        accessibilityState={{ expanded }}
        onPress={() => setExpanded(!expanded)}
      />
      {expanded && (
        <Animated.View
          entering={reduceMotion ? undefined : FadeIn.duration(motion.fade)}
          style={{
            paddingHorizontal: space.regular,
            paddingBottom: space.regular,
            gap: space.small,
          }}
        >
          {children}
        </Animated.View>
      )}
    </View>
  );
}
