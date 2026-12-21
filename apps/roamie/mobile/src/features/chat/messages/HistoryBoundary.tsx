// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { useState } from 'react';
import { View } from 'react-native';
import { Action } from '../../../design/primitives/Action';
import { Text } from '../../../design/primitives/Text';
import { size } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';

// Removing the paging control at the top of an inverted list can clamp the
// current offset before the new rows are measured. Preserve its actual height,
// including a wrapped label at large text sizes, through the last page.
export function HistoryBoundary({
  atStart,
  loading,
  loadEarlier,
}: {
  atStart: boolean;
  loading: boolean;
  loadEarlier: () => void;
}) {
  const { t } = useLanguage();
  const [height, setHeight] = useState<number>(size.action);
  if (atStart) {
    return (
      <View style={{ minHeight: height, justifyContent: 'center' }}>
        <Text tone="secondary" variant="detail" style={{ textAlign: 'center' }}>
          {t('historyStart')}
        </Text>
      </View>
    );
  }
  return (
    <Action
      label={t('earlier')}
      busy={loading}
      onPress={loadEarlier}
      onLayout={({ nativeEvent }) => setHeight(nativeEvent.layout.height)}
    />
  );
}
