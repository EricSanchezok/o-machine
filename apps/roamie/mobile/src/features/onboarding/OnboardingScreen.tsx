// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { ClipboardPaste, QrCode, ShieldCheck } from 'lucide-react-native';
import { useCallback, useEffect, useRef, useState } from 'react';
import { ScrollView, View } from 'react-native';
import { RoamieAvatar } from '../../avatar/RoamieAvatar';
import { native } from '../../bridge/client';
import { useCommand } from '../../bridge/operations';
import type { PairingPreview } from '../../bridge/types';
import { Action } from '../../design/primitives/Action';
import { Page, Sheet } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { radius, size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { formatMoment } from '../../i18n/locale';

export function OnboardingScreen({
  back,
  visible,
  link,
  paired,
}: {
  back?: () => void;
  visible: boolean;
  link: boolean;
  paired: () => void;
}) {
  const { t, language } = useLanguage();
  const { colors } = useTheme();
  const [preview, setPreview] = useState<PairingPreview | null>(null);
  const { busy, run } = useCommand();
  const handled = useRef(false);
  const begin = useCallback(
    (source: 'scan' | 'paste' | 'link') =>
      run(async () => {
        setPreview(await native.previewPairing(source));
      }),
    [run],
  );
  useEffect(() => {
    if (link && !handled.current) {
      handled.current = true;
      void begin('link');
    }
  }, [link, begin]);

  function resolve(accept: boolean) {
    void run(async () => {
      setPreview(null);
      await native.resolvePairing(accept);
      if (accept) paired();
    });
  }
  return (
    <Page title={back ? t('newMachine') : undefined} back={back} scroll={false}>
      <ScrollView
        contentContainerStyle={{
          padding: space.wide,
          paddingBottom: space.wide,
          flexGrow: 1,
        }}
      >
        <View
          style={{
            flex: 1,
            alignItems: 'center',
            justifyContent: 'center',
            gap: space.regular,
            paddingVertical: space.hero,
          }}
        >
          <RoamieAvatar visible={visible && !preview} size={118} />
          <Text accessibilityRole="header" variant="display" style={{ textAlign: 'center' }}>
            {t('appName')}
          </Text>
          <Text variant="title" style={{ marginTop: space.section, textAlign: 'center' }}>
            {t('connectTitle')}
          </Text>
          <Text tone="secondary" style={{ textAlign: 'center', maxWidth: 340 }}>
            {t('connectHint')}
          </Text>
        </View>
        <View style={{ gap: space.medium, width: '100%', maxWidth: 420, alignSelf: 'center' }}>
          <Action
            label={t('scan')}
            icon={QrCode}
            tone="primary"
            busy={busy}
            testID="scan-ticket"
            onPress={() => begin('scan')}
            style={{ minHeight: size.bar }}
          />
          <Action
            label={t('paste')}
            icon={ClipboardPaste}
            tone="surface"
            disabled={busy}
            testID="paste-ticket"
            onPress={() => begin('paste')}
            style={{ minHeight: size.bar }}
          />
        </View>
      </ScrollView>
      {preview && (
        <Sheet title={t('verify')} dismiss={() => resolve(false)}>
          <Text variant="detail" tone="secondary">
            {t('verifyHint')}
          </Text>
          <View
            style={{
              backgroundColor: colors.raised,
              padding: space.regular,
              borderRadius: radius.medium,
              gap: space.small,
            }}
          >
            <Text selectable variant="code">
              {preview.machine_id}
            </Text>
            <Text tone="secondary" variant="detail">
              {t('expires', { time: formatMoment(preview.expires_at_ms, language) })}
            </Text>
          </View>
          <Action
            label={t('connect')}
            icon={ShieldCheck}
            tone="primary"
            testID="confirm-pair"
            busy={busy}
            onPress={() => resolve(true)}
          />
        </Sheet>
      )}
    </Page>
  );
}
