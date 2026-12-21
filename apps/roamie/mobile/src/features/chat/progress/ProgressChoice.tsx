// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Pin from 'lucide-react-native/icons/pin';
import PinOff from 'lucide-react-native/icons/pin-off';
import { useState } from 'react';
import { View } from 'react-native';
import { native } from '../../../bridge/client';
import { useCommand } from '../../../bridge/operations';
import type { ActiveHome } from '../../../bridge/types';
import { Action, Row } from '../../../design/primitives/Action';
import { Text } from '../../../design/primitives/Text';
import { space } from '../../../design/tokens';
import { useLanguage } from '../../../i18n/Language';

export function ProgressChoice({ home, bot }: { home: ActiveHome; bot: string | null }) {
  const { language, t } = useLanguage();
  const { run, busy } = useCommand();
  const { progress } = home;
  const reference = progress?.reference ?? null;
  const [reviewedReference, setReviewedReference] = useState<string | null>();
  const [widgetOnly, setWidgetOnly] = useState(false);
  const tracking = progress?.pairing === home.active && progress.bot_id === bot;
  if (tracking) {
    const clock = new Intl.DateTimeFormat(language, { hour: 'numeric', minute: '2-digit' });
    const summary = t('trackSummary', {
      time: clock.format(progress.expires_at_ms),
      observed: clock.format(progress.observed_at_ms),
    });
    return (
      <Row
        icon={PinOff}
        title={t('trackStop')}
        detail={widgetOnly ? [summary, t('trackWidgetOnly')].join('\n') : summary}
        busy={busy}
        onPress={() => run(() => native.unpinProgress(progress.reference))}
      />
    );
  }
  if (reviewedReference !== reference) {
    return (
      <Row
        icon={Pin}
        title={t(progress ? 'trackInstead' : bot ? 'trackProgress' : 'trackMain')}
        detail={t('trackDuration')}
        onPress={() => setReviewedReference(reference)}
      />
    );
  }
  return (
    <View style={{ gap: space.medium, padding: space.medium }}>
      {progress && <Text>{t('trackOther')}</Text>}
      <Text variant="detail" tone="secondary">
        {t('trackExplanation')}
      </Text>
      <Action
        label={t(progress ? 'trackInstead' : 'trackProgress')}
        tone="primary"
        busy={busy}
        onPress={() =>
          run(async () => {
            const enabled = await native.pinProgress(home.session.generation, bot, reference);
            setReviewedReference(undefined);
            setWidgetOnly(!enabled);
          })
        }
      />
      {progress && (
        <Action
          label={t('trackStopOther')}
          disabled={busy}
          onPress={() =>
            run(async () => {
              await native.unpinProgress(progress.reference);
              setReviewedReference(undefined);
            })
          }
        />
      )}
      <Action label={t('cancel')} disabled={busy} onPress={() => setReviewedReference(undefined)} />
    </View>
  );
}
