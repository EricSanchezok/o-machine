// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ChevronDown from 'lucide-react-native/icons/chevron-down';
import ChevronUp from 'lucide-react-native/icons/chevron-up';
import { type ReactNode, useRef, useState } from 'react';
import { View } from 'react-native';
import Animated, { FadeIn } from 'react-native-reanimated';
import type { Glyph } from '../../../design/glyphs';
import { Row } from '../../../design/primitives/Action';
import { useTheme } from '../../../design/Theme';
import { motion, radius, size, space } from '../../../design/tokens';
import type { AnchorDetails } from '../timeline/useConversationList';

// Preserve the reader's place while keeping newly opened content reachable.
export function TimelineDetails({
  icon: Icon,
  title,
  detail,
  onToggle,
  children,
}: {
  icon: Glyph;
  title: string;
  detail?: string;
  onToggle?: AnchorDetails;
  children: ReactNode;
}) {
  const [expanded, setExpanded] = useState(false);
  const row = useRef<View>(null);
  const restorePosition = useRef<(() => void) | null>(null);
  const { colors, reduceMotion } = useTheme();
  const Indicator = expanded ? ChevronUp : ChevronDown;
  return (
    <View
      ref={row}
      onLayout={() => {
        restorePosition.current?.();
        restorePosition.current = null;
      }}
      style={{ backgroundColor: colors.incoming, borderRadius: radius.bubble }}
    >
      <Row
        icon={Icon}
        title={title}
        titleLines={2}
        detail={detail}
        trailing={<Indicator size={size.smallIcon} color={colors.secondary} />}
        accessibilityState={{ expanded }}
        onPress={() => {
          restorePosition.current = row.current && onToggle ? onToggle(row.current) : null;
          setExpanded(!expanded);
        }}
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
