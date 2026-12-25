// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Constants from 'expo-constants';
import ChevronDown from 'lucide-react-native/icons/chevron-down';
import ChevronUp from 'lucide-react-native/icons/chevron-up';
import { useState } from 'react';
import { View } from 'react-native';
import { BrandMark } from '../../design/BrandMark';
import { Row } from '../../design/primitives/Action';
import { Group } from '../../design/primitives/Page';
import { Sheet } from '../../design/primitives/Sheet';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { openSourceLicenses } from './openSourceLicenses';

export function AboutSheet({ dismiss }: { dismiss: () => void }) {
  const { t } = useLanguage();
  const { colors } = useTheme();
  const [expandedLicense, setExpandedLicense] = useState<string>();
  const version = Constants.expoConfig?.version;
  return (
    <Sheet title={t('aboutRoamie')} dismiss={dismiss}>
      <View style={{ alignItems: 'center', gap: space.medium, paddingVertical: space.medium }}>
        <BrandMark size={size.thumbnail} />
        {version && (
          <Text variant="detail" tone="secondary">
            {t('appVersion', { version })}
          </Text>
        )}
      </View>
      <Group title={t('openSourceLicenses')}>
        {openSourceLicenses.map(({ name, license }) => {
          const expanded = expandedLicense === name;
          const Chevron = expanded ? ChevronUp : ChevronDown;
          return (
            <View key={name}>
              <Row
                title={name}
                accessibilityState={{ expanded }}
                trailing={<Chevron size={size.smallIcon} color={colors.secondary} />}
                onPress={() => setExpandedLicense(expanded ? undefined : name)}
              />
              {expanded && (
                <Text selectable variant="detail" style={{ padding: space.regular, paddingTop: 0 }}>
                  {license}
                </Text>
              )}
            </View>
          );
        })}
      </Group>
    </Sheet>
  );
}
