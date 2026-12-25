// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Bell from 'lucide-react-native/icons/bell';
import X from 'lucide-react-native/icons/x';
import { useEffect, useRef, useState } from 'react';
import { View } from 'react-native';
import { native } from '../../bridge/client';
import { notificationOffer, notificationOptions } from '../../bridge/notifications';
import { useCommand } from '../../bridge/operations';
import { useNotifications } from '../../bridge/useNotifications';
import { Action } from '../../design/primitives/Action';
import { space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';

export function NotificationOffer({
  generation,
  visible,
  openSettings,
}: {
  generation: string;
  visible: boolean;
  openSettings: () => void;
}) {
  const { t } = useLanguage();
  const { directory, loading, refresh } = useNotifications(generation);
  const { run, busy } = useCommand();
  const attempted = useRef(false);
  const mounted = useRef(true);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
    };
  }, []);
  const [needsAttention, setNeedsAttention] = useState(false);
  const now = Date.now();
  const view = directory && notificationOptions(directory, now);
  const offer = directory && view ? notificationOffer(directory, now, view) : undefined;
  const namespace = view?.lockedNamespace ?? view?.brokers[0]?.namespace;
  useEffect(() => {
    if (!visible || offer !== 'automatic' || !namespace || attempted.current || loading) return;
    attempted.current = true;
    void native
      .enableNotifications(generation, namespace, null)
      .catch(() => {
        if (mounted.current) setNeedsAttention(true);
      })
      .finally(() => {
        if (mounted.current) refresh();
      });
  }, [visible, offer, generation, namespace, refresh, loading]);
  if (!visible || !offer || (offer === 'automatic' && !needsAttention)) return null;
  function enable() {
    if (offer === 'settings') return native.openNotificationSettings();
    if (offer === 'choose' || !namespace) return openSettings();
    void run(async () => {
      try {
        await native.enableNotifications(generation, namespace, view?.lockedChannel ?? null);
      } finally {
        refresh();
      }
    });
  }
  return (
    <View style={{ flexDirection: 'row', alignItems: 'center', paddingHorizontal: space.medium }}>
      <Action
        label={t(offer === 'retry' ? 'notificationResume' : 'notificationOffer')}
        icon={Bell}
        tone="subtle"
        style={{ flex: 1 }}
        onPress={enable}
        busy={busy}
        disabled={loading}
      />
      <Action
        label={t('notificationLater')}
        icon={X}
        iconOnly
        tone="subtle"
        disabled={busy || loading}
        onPress={() => run(() => native.deferNotifications(generation))}
      />
    </View>
  );
}
