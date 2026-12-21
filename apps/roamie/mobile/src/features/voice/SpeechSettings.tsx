// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import AudioLines from 'lucide-react-native/icons/audio-lines';
import Play from 'lucide-react-native/icons/play';
import RefreshCw from 'lucide-react-native/icons/refresh-cw';
import Square from 'lucide-react-native/icons/square';
import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from 'react';
import { ActivityIndicator, View } from 'react-native';
import { usePreviewOwner } from '../../bridge/audio';
import { native, request } from '../../bridge/client';
import { failureCode, failureTitle } from '../../bridge/failure';
import { useCommand, useResource } from '../../bridge/operations';
import type { ActiveHome, SpeechProfile } from '../../bridge/types';
import { Action, Row } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { EmptyState, Group, Page } from '../../design/primitives/Page';
import { Sheet } from '../../design/primitives/Sheet';
import { Text } from '../../design/primitives/Text';
import { space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';

export function SpeechSettings({
  home,
  back,
  instance,
}: {
  home: ActiveHome;
  back: () => void;
  instance?: string;
}) {
  const [requested, setRequested] = useState(instance);
  const { t, language } = useLanguage();
  const showDialog = useDialog();
  const { generation } = home.session;
  const { run, busy } = useCommand();
  const directory = useResource(
    useCallback(async () => {
      const preferred = requested ?? (await native.speechTarget(generation));
      return request(generation, 'speech_directory', { preferred });
    }, [generation, requested]),
  );
  const [voiceChoice, setVoiceChoice] = useState<{ namespace: string; voice: string }>();
  const [notice, setNotice] = useState<'changed' | 'unknownOutcome'>();
  const owner = useId();
  const previewActive = usePreviewOwner() === owner;
  const activeGeneration = useRef<string | undefined>(undefined);
  const [details, setDetails] = useState<SpeechProfile>();
  const service = directory.value?.selected;
  const voice =
    voiceChoice &&
    service?.namespace === voiceChoice.namespace &&
    service.voices.includes(voiceChoice.voice)
      ? voiceChoice.voice
      : (service?.saved_voice ?? service?.voice);
  const previewLabel = previewActive ? t('stopPreview') : voice && t('testCandidate', { voice });
  const pendingRevision =
    service?.saved_revision !== service?.revision ? service?.saved_revision : null;
  const stop = useCallback(
    () => native.voice(generation, 'stop_preview', owner),
    [generation, owner],
  );

  useLayoutEffect(() => {
    activeGeneration.current = generation;
    return () => {
      activeGeneration.current = undefined;
      void stop().catch(() => {});
    };
  }, [generation, stop]);

  async function togglePreview() {
    try {
      if (previewActive) {
        await stop();
        return;
      }
      if (!service || !voice) return;
      await native.previewVoice(
        generation,
        owner,
        service.namespace,
        voice,
        language === 'zh-Hans',
      );
      // The previous screen may have closed before native playback started.
      if (activeGeneration.current !== generation) await stop();
    } catch (error) {
      if (activeGeneration.current === generation) throw error;
    }
  }

  useEffect(() => {
    // Give a newly saved revision one automatic recheck. If the service stays
    // behind, show both values until the user explicitly refreshes.
    if (!pendingRevision) return;
    const timer = setTimeout(directory.refresh, 2200);
    return () => clearTimeout(timer);
  }, [pendingRevision, directory.refresh]);

  function confirm(selected: SpeechProfile, next: string) {
    const revision = selected.saved_revision;
    if (!revision) return;
    showDialog(
      t('shared'),
      t('saveChange', {
        field: t('voice'),
        name: home.machine.label,
        before: selected.saved_voice ?? selected.voice,
        after: next,
      }),
      [
        { text: t('cancel'), style: 'cancel' },
        {
          text: t('save'),
          onPress: () =>
            void run(async () => {
              if (previewActive) await stop();
              setNotice(undefined);
              try {
                await request(generation, 'change_shared_voice', {
                  namespace: selected.namespace,
                  voice: next,
                  revision,
                });
                setVoiceChoice(undefined);
              } catch (error) {
                const failure = failureTitle(error);
                if (failureCode(error) === 'stale_operation') setNotice('changed');
                else if (failure === 'networkRequired' || failure === 'unknownOutcome') {
                  setNotice('unknownOutcome');
                } else throw error;
              } finally {
                directory.refresh();
              }
            }),
        },
      ],
    );
  }

  return (
    <Page
      title={t('voice')}
      back={back}
      action={
        <Action
          iconOnly
          icon={RefreshCw}
          label={t('refresh')}
          disabled={busy}
          onPress={directory.refresh}
        />
      }
      footer={
        previewLabel && (
          <View style={{ gap: space.small }}>
            <Action
              label={previewLabel}
              tone="surface"
              icon={previewActive ? Square : Play}
              disabled={
                busy ||
                (!previewActive && (!service?.configured || directory.loading || !!directory.error))
              }
              onPress={() => void run(togglePreview)}
            />
            {service?.saved_revision != null && voice && voice !== service.saved_voice && (
              <Action
                label={t('save')}
                tone="primary"
                busy={busy}
                disabled={directory.loading || !!directory.error}
                onPress={() => confirm(service, voice)}
              />
            )}
          </View>
        )
      }
    >
      {directory.loading && !directory.value && (
        <ActivityIndicator accessibilityLabel={t('loading')} />
      )}
      {!!directory.error && <Text tone="danger">{t(failureTitle(directory.error))}</Text>}
      {notice && (
        <Text accessibilityLiveRegion="polite" tone="danger">
          {t(notice)}
        </Text>
      )}
      {!directory.loading && directory.value?.instances.length === 0 && (
        <EmptyState title={t('noSpeech')} />
      )}
      {directory.value &&
        (directory.value.instances.length > 1 || !service) &&
        directory.value.instances.length > 0 && (
          <Group title={t('voiceSelection')}>
            {directory.value.instances.map((name) => (
              <Row
                key={name}
                title={name}
                checked={service?.namespace === name}
                disabled={busy}
                onPress={() =>
                  void run(async () => {
                    if (previewActive) await stop();
                    await native.selectSpeech(generation, name);
                    setRequested(undefined);
                    setVoiceChoice(undefined);
                    setNotice(undefined);
                    directory.refresh();
                  })
                }
              />
            ))}
          </Group>
        )}
      {service && (
        <>
          <Group>
            <Row
              icon={AudioLines}
              title={service.provider}
              detail={
                service.configured ? t('activeVoice', { voice: service.voice }) : t('notConfigured')
              }
              disclosure
              onPress={() => setDetails(service)}
            />
          </Group>
          {details === service && (
            <Sheet title={t('speechProvider')} dismiss={() => setDetails(undefined)}>
              <Row title={t('recognitionModel')} detail={service.recognition_model} />
              <Row title={t('synthesisModel')} detail={service.synthesis_model} />
            </Sheet>
          )}
          {!!pendingRevision && !!service.saved_voice && (
            <Text tone="secondary">
              {t('savedVoice', { voice: service.saved_voice })} {t('applying')}
            </Text>
          )}
          <Group>
            {service.voices.map((option) => (
              <Row
                key={option}
                title={option}
                checked={voice === option}
                disabled={busy}
                onPress={() =>
                  void run(async () => {
                    if (previewActive) await stop();
                    setVoiceChoice({ namespace: service.namespace, voice: option });
                    setNotice(undefined);
                  })
                }
              />
            ))}
          </Group>
          {service.saved_revision != null && (
            <Text variant="detail" tone="secondary">
              {t('sharedVoice')}
            </Text>
          )}
        </>
      )}
    </Page>
  );
}
