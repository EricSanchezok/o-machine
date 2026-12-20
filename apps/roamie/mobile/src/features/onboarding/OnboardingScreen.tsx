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
  consumeLink,
  paired,
}: {
  back?: () => void;
  visible: boolean;
  link: string | null;
  consumeLink: () => void;
  paired: () => void;
}) {
  const { t, language } = useLanguage();
  const { colors } = useTheme();
  const [preview, setPreview] = useState<(PairingPreview & { fromLink: boolean }) | null>(null);
  const { busy, run } = useCommand();
  const handled = useRef<string | null>(null);
  const pending = useRef<string | null>(null);
  const mounted = useRef(true);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      const id = pending.current;
      pending.current = null;
      if (id) void native.resolvePairing(id, false).catch(() => {});
    };
  }, []);

  const begin = useCallback(
    (source: 'scan' | 'paste' | 'link') =>
      run(async () => {
        const fromLink = source === 'link';
        try {
          const result = await native.previewPairing(source, fromLink ? link : null);
          if (!result) {
            if (fromLink) consumeLink();
            return;
          }
          if (!mounted.current) {
            await native.resolvePairing(result.id, false);
            return;
          }
          pending.current = result.id;
          setPreview({ ...result, fromLink });
        } catch (error) {
          if (fromLink) consumeLink();
          throw error;
        }
      }),
    [run, link, consumeLink],
  );
  useEffect(() => {
    if (visible && !busy && !preview && link && handled.current !== link) {
      handled.current = link;
      void begin('link');
    }
  }, [link, begin, busy, preview, visible]);

  function resolve(accept: boolean) {
    if (!preview) return;
    void run(async () => {
      pending.current = null;
      setPreview(null);
      try {
        await native.resolvePairing(preview.id, accept);
        if (accept) paired();
      } finally {
        if (preview.fromLink) consumeLink();
      }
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
