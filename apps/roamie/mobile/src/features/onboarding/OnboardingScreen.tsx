// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ClipboardPaste from 'lucide-react-native/icons/clipboard-paste';
import QrCode from 'lucide-react-native/icons/qr-code';
import ShieldCheck from 'lucide-react-native/icons/shield-check';
import { useCallback, useEffect, useRef, useState } from 'react';
import { ScrollView, useWindowDimensions, View } from 'react-native';
import Animated, {
  Easing,
  type EntryAnimationsValues,
  FadeInDown,
  withDelay,
  withTiming,
} from 'react-native-reanimated';
import { useSafeAreaInsets } from 'react-native-safe-area-context';
import { native } from '../../bridge/client';
import { failureCode } from '../../bridge/failure';
import { useCommand } from '../../bridge/operations';
import type { PairingPreview } from '../../bridge/types';
import { BrandMark } from '../../design/BrandMark';
import { PreferencesIcon } from '../../design/glyphs';
import { Action } from '../../design/primitives/Action';
import { Page } from '../../design/primitives/Page';
import { Sheet } from '../../design/primitives/Sheet';
import { Text } from '../../design/primitives/Text';
import { useTheme } from '../../design/Theme';
import { motion, radius, size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { formatMoment } from '../../i18n/locale';
import { settlePairingPreview } from './pairing';

type PairingSource = 'scan' | 'paste' | 'link';

export function OnboardingScreen({
  back,
  settings,
  visible,
  link,
  consumeLink,
  paired,
}: {
  back?: () => void;
  settings?: () => void;
  visible: boolean;
  link: string | null;
  consumeLink: () => void;
  paired: () => void;
}) {
  const { t } = useLanguage();
  const { reduceMotion } = useTheme();
  const { height, fontScale } = useWindowDimensions();
  const { top } = useSafeAreaInsets();
  const compact = height / fontScale < 500;
  const [preview, setPreview] = useState<(PairingPreview & { fromLink: boolean }) | null>(null);
  const { busy, run } = useCommand();
  const [reading, setReading] = useState<PairingSource>();
  const [cameraDenied, setCameraDenied] = useState(false);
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
    (source: PairingSource) =>
      run(async () => {
        const fromLink = source === 'link';
        setReading(source);
        try {
          const result = await native.previewPairing(source, fromLink ? link : null);
          if (source === 'scan') setCameraDenied(false);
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
          if (source === 'scan' && failureCode(error) === 'permission_required') {
            setCameraDenied(true);
            return;
          }
          throw error;
        } finally {
          setReading(undefined);
        }
      }),
    [run, link, consumeLink],
  );
  useEffect(() => {
    if (!link) handled.current = null;
    if (visible && !busy && !preview && link && handled.current !== link) {
      handled.current = link;
      void begin('link');
    }
  }, [link, begin, busy, preview, visible]);

  const fromSplash = !reduceMotion && !compact && !back && !link;
  const revealContent = reduceMotion
    ? undefined
    : FadeInDown.delay(fromSplash ? motion.reveal : motion.press).duration(motion.reveal);

  // Set the first frame on the UI thread. The final layout already accounts
  // for localized line wrapping and the height of the actions below it.
  function enterFromSplash({ targetOriginY, windowHeight }: EntryAnimationsValues) {
    'worklet';
    const markCenter = top + targetOriginY + space.wide + size.welcomeMark / 2;
    const move = withTiming(0, { duration: motion.settle, easing: Easing.inOut(Easing.quad) });
    return {
      initialValues: { transform: [{ translateY: windowHeight / 2 - markCenter }] },
      animations: { transform: [{ translateY: withDelay(motion.press, move) }] },
    };
  }

  function resolve(accept: boolean) {
    if (!preview) return;
    const current = preview;
    void run(async () => {
      await settlePairingPreview(current, accept, {
        clearPending: () => {
          pending.current = null;
          setPreview(null);
        },
        consumeLink,
        resolvePairing: (id, accepted) => native.resolvePairing(id, accepted),
        paired,
      });
    });
  }
  return (
    <Page title={back ? t('pairMachine') : undefined} back={back} scroll={false} fadeIn={false}>
      <ScrollView
        contentContainerStyle={{
          paddingHorizontal: space.wide,
          paddingTop: compact || settings ? space.small : space.wide,
          paddingBottom: compact ? space.small : space.wide,
          flexGrow: 1,
        }}
      >
        {settings && (
          <Action
            label={t('settings')}
            icon={PreferencesIcon}
            iconOnly
            disabled={busy}
            onPress={settings}
            style={{ alignSelf: 'flex-end' }}
          />
        )}
        <Animated.View
          entering={fromSplash ? enterFromSplash : undefined}
          style={{
            marginVertical: 'auto',
            alignItems: 'center',
            gap: compact ? space.tiny : space.medium,
            paddingVertical: compact ? space.medium : space.wide,
          }}
        >
          <BrandMark size={compact ? size.thumbnail : size.welcomeMark} />
          <Animated.View
            entering={revealContent}
            style={{ gap: compact ? space.tiny : space.medium, alignItems: 'center' }}
          >
            <Text accessibilityRole="header" variant="display" style={{ textAlign: 'center' }}>
              {t('appName')}
            </Text>
            <Text
              tone="secondary"
              accessibilityLiveRegion="polite"
              style={{ textAlign: 'center', maxWidth: 340 }}
            >
              {t(cameraDenied ? 'connectWithoutCamera' : 'connectHint')}
            </Text>
          </Animated.View>
        </Animated.View>
        <Animated.View
          entering={revealContent}
          style={{
            gap: compact ? space.tiny : space.medium,
            width: '100%',
            maxWidth: 420,
            alignSelf: 'center',
          }}
        >
          <Action
            label={t('scan')}
            icon={QrCode}
            tone={cameraDenied ? 'surface' : 'primary'}
            busy={reading === 'scan'}
            disabled={busy}
            testID="scan-ticket"
            onPress={() => begin('scan')}
            style={{ minHeight: size.bar }}
          />
          <Action
            label={t('paste')}
            icon={ClipboardPaste}
            tone={cameraDenied ? 'primary' : 'surface'}
            busy={reading === 'paste'}
            disabled={busy}
            testID="paste-ticket"
            onPress={() => begin('paste')}
            style={{ minHeight: size.bar }}
          />
          {cameraDenied && (
            <Action
              label={t('openSettings')}
              tone="plain"
              disabled={busy}
              onPress={() => native.openSettings()}
            />
          )}
          {busy && (!reading || reading === 'link') && (
            <Text accessibilityLiveRegion="polite" tone="secondary" style={{ textAlign: 'center' }}>
              {t('connecting')}
            </Text>
          )}
        </Animated.View>
      </ScrollView>
      {preview && (
        <PairingReview
          key={preview.id}
          preview={preview}
          visible={visible}
          busy={busy}
          resolve={resolve}
        />
      )}
    </Page>
  );
}

function PairingReview({
  preview,
  visible,
  busy,
  resolve,
}: {
  preview: PairingPreview;
  visible: boolean;
  busy: boolean;
  resolve: (accept: boolean) => void;
}) {
  const { t, language } = useLanguage();
  const { colors } = useTheme();
  const expiresAt = preview.expires_at_ms;
  const [expired, setExpired] = useState(() => expiresAt <= Date.now());

  // Background timers may be suspended. Recheck on return, and leave the
  // authoritative deadline check to the runtime immediately before pairing.
  useEffect(() => {
    if (!visible || expired) return;
    let timer: ReturnType<typeof setTimeout>;
    function checkExpiry() {
      const remaining = expiresAt - Date.now();
      if (remaining <= 0) setExpired(true);
      else timer = setTimeout(checkExpiry, Math.min(remaining, 2_147_483_647));
    }
    checkExpiry();
    return () => clearTimeout(timer);
  }, [visible, expiresAt, expired]);

  return (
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
        <Text
          accessibilityLiveRegion="polite"
          tone={expired ? 'danger' : 'secondary'}
          variant="detail"
        >
          {expired ? t('expiredTicket') : t('expires', { time: formatMoment(expiresAt, language) })}
        </Text>
      </View>
      {expired ? (
        <Action label={t('done')} tone="primary" busy={busy} onPress={() => resolve(false)} />
      ) : (
        <Action
          label={t('connect')}
          icon={ShieldCheck}
          tone="primary"
          testID="confirm-pair"
          busy={busy}
          onPress={() => resolve(true)}
        />
      )}
    </Sheet>
  );
}
