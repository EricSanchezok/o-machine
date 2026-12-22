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
  openSettings,
}: {
  generation: string;
  openSettings: () => void;
}) {
  const { t } = useLanguage();
  const { directory, loading, refresh } = useNotifications(generation);
  const { run, busy } = useCommand();
  const attempted = useRef(false);
  const [needsAttention, setNeedsAttention] = useState(false);
  const offer = directory && notificationOffer(directory);
  const view = directory && notificationOptions(directory);
  const namespace = view?.lockedNamespace ?? view?.brokers[0]?.namespace;
  const reminderAt = directory?.reminderAt;
  useEffect(() => {
    if (!reminderAt || reminderAt <= Date.now()) return;
    const timer = setTimeout(refresh, Math.min(3 * 86400000, reminderAt - Date.now()) + 100);
    return () => clearTimeout(timer);
  }, [refresh, reminderAt]);
  useEffect(() => {
    if (offer !== 'automatic' || !namespace || attempted.current || loading) return;
    attempted.current = true;
    void native
      .enableNotifications(generation, namespace, null)
      .catch(() => setNeedsAttention(true))
      .finally(refresh);
  }, [offer, generation, namespace, refresh, loading]);
  if (!offer || (offer === 'automatic' && !needsAttention)) return null;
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
        disabled={busy}
        onPress={() => run(() => native.deferNotifications(generation))}
      />
    </View>
  );
}
