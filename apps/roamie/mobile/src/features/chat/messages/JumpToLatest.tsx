// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ArrowDown from 'lucide-react-native/icons/arrow-down';
import CornerDownLeft from 'lucide-react-native/icons/corner-down-left';
import Animated, { FadeInDown, FadeOutDown } from 'react-native-reanimated';
import { Action } from '../../../design/primitives/Action';
import { useTheme } from '../../../design/Theme';
import { motion, space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';

export function JumpToLatest({
  onPress,
  returnToReply = false,
  inHeader = false,
}: {
  onPress: () => void;
  returnToReply?: boolean;
  inHeader?: boolean;
}) {
  const { t } = useLanguage();
  const { reduceMotion } = useTheme();
  return (
    <Animated.View
      entering={reduceMotion ? undefined : FadeInDown.duration(motion.reveal)}
      exiting={reduceMotion ? undefined : FadeOutDown.duration(motion.fade)}
      style={!inHeader && { position: 'absolute', bottom: space.small, right: space.regular }}
    >
      <Action
        label={t(returnToReply ? 'returnToReply' : 'latest')}
        icon={returnToReply ? CornerDownLeft : ArrowDown}
        testID={returnToReply ? 'return-to-reply' : 'latest'}
        iconOnly
        tone="floating"
        onPress={onPress}
      />
    </Animated.View>
  );
}
