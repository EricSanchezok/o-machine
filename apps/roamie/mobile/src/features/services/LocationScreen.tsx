// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import MapPin from 'lucide-react-native/icons/map-pin';
import { useEffect } from 'react';
import { AppState } from 'react-native';
import { native } from '../../bridge/client';
import { useResource } from '../../bridge/operations';
import { Action, Row } from '../../design/primitives/Action';
import { Group, Page } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { useLanguage } from '../../i18n/Language';

const labels = {
  undetermined: 'locationNotRequested',
  denied: 'locationDenied',
  approximate: 'locationApproximate',
  precise: 'locationPrecise',
} as const;

async function readPermission() {
  return native.locationPermission();
}

// This page only describes the OS grant for this phone. It cannot grant access,
// ask for coordinates, select an extension instance or trigger a location watch.
export function LocationScreen({ back }: { back: () => void }) {
  const { t } = useLanguage();
  const { value, loading, error, refresh } = useResource(readPermission);
  useEffect(() => {
    const subscription = AppState.addEventListener('change', (state) => {
      if (state === 'active') refresh();
    });
    return () => subscription.remove();
  }, [refresh]);
  return (
    <Page title={t('location')} back={back}>
      <Group>
        <Row
          icon={MapPin}
          title={t('locationPermission')}
          detail={t(loading ? 'loading' : value ? labels[value] : 'unavailable')}
        />
      </Group>
      <Text variant="detail" tone="secondary">
        {t('locationUse')}
      </Text>
      <Text variant="detail" tone="secondary">
        {t('locationVisibility')}
      </Text>
      {error ? <Action label={t('retry')} onPress={refresh} /> : null}
      <Action tone="surface" label={t('openDevice')} onPress={() => native.openSettings()} />
    </Page>
  );
}
