// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import Check from 'lucide-react-native/icons/check';
import Play from 'lucide-react-native/icons/play';
import RefreshCw from 'lucide-react-native/icons/refresh-cw';
import Square from 'lucide-react-native/icons/square';
import { useCallback, useEffect, useState } from 'react';
import { ActivityIndicator, View } from 'react-native';
import { native, request } from '../../bridge/client';
import { failureCode, failureTitle } from '../../bridge/failure';
import { useCommand, useResource } from '../../bridge/operations';
import type { ActiveHome, SpeechProfile } from '../../bridge/types';
import { Action, Row } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { Group, Page } from '../../design/primitives/Page';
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
  const [playing, setPlaying] = useState(false);
  const service = directory.value?.selected;
  const voice =
    voiceChoice &&
    service?.namespace === voiceChoice.namespace &&
    service.voices.includes(voiceChoice.voice)
      ? voiceChoice.voice
      : (service?.saved_voice ?? service?.voice);
  const pendingRevision =
    service?.saved_revision !== service?.revision ? service?.saved_revision : null;
  const stop = useCallback(() => native.voice(generation, 'stop', ''), [generation]);

  useEffect(() => {
    let preview = false;
    const subscription = native.addListener('audio', (event) => {
      preview = event.preview;
      setPlaying(preview);
    });
    return () => {
      subscription.remove();
      if (preview) void stop().catch(() => {});
    };
  }, [stop]);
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
              if (playing) await stop();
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
        service &&
        voice && (
          <View style={{ gap: space.small }}>
            <Action
              label={playing ? t('stopPlayback') : t('testCandidate', { voice })}
              tone="surface"
              icon={playing ? Square : Play}
              disabled={
                busy ||
                (!playing && (!service.configured || directory.loading || !!directory.error))
              }
              onPress={() =>
                void run(() =>
                  playing
                    ? stop()
                    : native.previewVoice(
                        generation,
                        service.namespace,
                        voice,
                        language === 'zh-Hans',
                      ),
                )
              }
            />
            {service.saved_revision != null && (
              <Action
                label={t('save')}
                tone="primary"
                busy={busy}
                disabled={voice === service.saved_voice || directory.loading || !!directory.error}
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
        <Text tone="secondary">{t('noSpeech')}</Text>
      )}
      {directory.value &&
        (directory.value.instances.length > 1 || !service) &&
        directory.value.instances.length > 0 && (
          <Group title={t('voiceSelection')}>
            {directory.value.instances.map((name) => (
              <Row
                key={name}
                title={name}
                icon={service?.namespace === name ? Check : undefined}
                disabled={busy}
                onPress={() =>
                  void run(async () => {
                    if (playing) await stop();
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
          <Group title={t('speechProvider')}>
            <View style={{ padding: space.regular, gap: space.tiny }}>
              <Text variant="title">{service.provider}</Text>
              <Text tone="secondary" variant="detail">
                {[service.recognition_model, service.synthesis_model].join(' · ')}
              </Text>
              <Text tone={service.configured ? 'live' : 'secondary'}>
                {service.configured
                  ? t('activeVoice', { voice: service.voice })
                  : t('notConfigured')}
              </Text>
              {!!pendingRevision && !!service.saved_voice && (
                <Text tone="secondary">
                  {t('savedVoice', { voice: service.saved_voice })} {t('applying')}
                </Text>
              )}
            </View>
          </Group>
          <Group title={t('voice')}>
            {service.voices.map((option) => (
              <Row
                key={option}
                title={option}
                icon={voice === option ? Check : undefined}
                accessibilityRole="radio"
                accessibilityState={{ checked: voice === option }}
                disabled={busy}
                onPress={() =>
                  void run(async () => {
                    if (playing) await stop();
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
