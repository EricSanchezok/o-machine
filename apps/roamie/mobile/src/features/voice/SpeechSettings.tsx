// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import AudioLines from 'lucide-react-native/icons/audio-lines';
import Gauge from 'lucide-react-native/icons/gauge';
import Play from 'lucide-react-native/icons/play';
import RefreshCw from 'lucide-react-native/icons/refresh-cw';
import SlidersHorizontal from 'lucide-react-native/icons/sliders-horizontal';
import Square from 'lucide-react-native/icons/square';
import { useCallback, useEffect, useMemo, useState } from 'react';
import { ActivityIndicator, View } from 'react-native';
import { RoamieAvatar } from '../../avatar/RoamieAvatar';
import { useAudio } from '../../bridge/audio';
import { native, request } from '../../bridge/client';
import { failureCode, failureTitle } from '../../bridge/failure';
import { useCommand, useResource } from '../../bridge/operations';
import type { ActiveHome, SpeechProfile } from '../../bridge/types';
import { Action, Row } from '../../design/primitives/Action';
import { useDialog } from '../../design/primitives/Dialog';
import { EmptyState, Group, Page } from '../../design/primitives/Page';
import { Text } from '../../design/primitives/Text';
import { size, space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { SpeakingSpeed, SpeechDetails, VoiceChoices } from './SpeechChoices';
import {
  type SpeechDraft,
  speechPreferences,
  unavailableSpeechHint,
  voiceTitles,
} from './speechPreferences';
import { useVoicePreview } from './useVoicePreview';

type Panel = 'voices' | 'speed' | 'service';

function SampleAvatar({ visible, playing }: { visible: boolean; playing: boolean }) {
  const audio = useAudio();
  return (
    <RoamieAvatar
      visible={visible}
      size={size.thumbnail}
      state={playing ? 'speaking' : 'idle'}
      level={playing ? audio.level : 0}
    />
  );
}

export function SpeechSettings({
  home,
  back,
  instance,
  visible,
}: {
  home: ActiveHome;
  back: () => void;
  instance?: string;
  visible: boolean;
}) {
  const { t, language } = useLanguage();
  const showDialog = useDialog();
  const { generation, environment } = home.session;
  const { run, busy } = useCommand();
  const [requested, setRequested] = useState(instance);
  const [draft, setDraft] = useState<SpeechDraft>();
  const [panel, setPanel] = useState<Panel>();
  const [notice, setNotice] = useState<'changed' | 'unknownOutcome' | 'saved'>();
  // The app may resume before the session reconnects. Re-read the directory
  // on admission, without replaying a preview or an unconfirmed write.
  const offline = environment.network === 'offline';
  const canLoad = visible && !offline && environment.data === 'connected';
  const directory = useResource(
    useCallback(async () => {
      if (!canLoad) return;
      const preferred = requested ?? (await native.speechTarget(generation));
      return request(generation, 'speech_directory', { preferred });
    }, [canLoad, generation, requested]),
  );
  const service = directory.value?.selected;
  const titles = useMemo(
    () => (service ? voiceTitles(service, language) : new Map<string, string>()),
    [service, language],
  );
  const selection = service && speechPreferences(service, draft);
  const pendingRevision = selection?.applying ? service?.saved_revision : null;
  const disabled = busy || directory.loading || !!directory.error || !!pendingRevision;
  const { playing, preview: playSample, stop } = useVoicePreview(generation, visible);

  useEffect(() => {
    if (!visible || !pendingRevision) return;
    // Retry reads only. A stopped service should not keep polling in the background.
    const timers = [1200, 4000, 12000].map((delay) => setTimeout(directory.refresh, delay));
    return () => {
      for (const timer of timers) clearTimeout(timer);
    };
  }, [visible, pendingRevision, directory.refresh]);

  function preview(voice: string) {
    if (!service || !selection || disabled) return;
    void run(() => playSample(service, voice, selection.speed));
  }

  function openPanel(next: Panel) {
    void stop().catch(() => {});
    setPanel(next);
  }

  function closePanel() {
    setPanel(undefined);
    if (panel === 'voices') void stop().catch(() => {});
  }

  function choose(edit: { voice: string } | { speed: number }) {
    if (!selection) return;
    closePanel();
    setDraft({ ...selection.edits, ...edit });
    setNotice(undefined);
  }

  function confirm(selected: SpeechProfile) {
    const revision = selected.saved_revision;
    if (!revision || !selection?.canSave) return;
    const { voice, speed } = selection;
    const describe = (id: string, rate: number | null) => {
      const name = titles.get(id) ?? id;
      return rate === null
        ? name
        : t('speechSummary', { voice: name, speed: t('speedValue', { speed: rate }) });
    };
    showDialog(
      t('shared'),
      t('confirmVoiceChange', {
        name: home.machine.label,
        before: describe(selected.voice, selected.synthesis_speed),
        after: describe(voice, speed),
      }),
      [
        { text: t('cancel'), style: 'cancel' },
        {
          text: t('save'),
          onPress: () =>
            void run(async () => {
              await stop();
              setNotice(undefined);
              try {
                await request(generation, 'change_shared_voice', {
                  namespace: selected.namespace,
                  voice,
                  revision,
                  synthesis_speed: speed === selected.synthesis_speed ? null : speed,
                });
                setDraft(undefined);
                setNotice('saved');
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

  const hint = service && unavailableSpeechHint(service);
  const canRead = service?.synthesis_state === 'configured';
  const canDictate = service?.recognition_state === 'configured';
  const instances = directory.value?.instances ?? [];
  return (
    <Page
      title={t('speechSettings')}
      back={back}
      action={
        <Action
          iconOnly
          icon={RefreshCw}
          label={t('refresh')}
          disabled={!canLoad || busy || directory.loading}
          onPress={() =>
            void run(async () => {
              await stop();
              setNotice(undefined);
              directory.refresh();
            })
          }
        />
      }
      footer={
        service &&
        selection?.canSave && (
          <Action
            label={t('save')}
            tone="primary"
            busy={busy}
            disabled={disabled}
            onPress={() => confirm(service)}
          />
        )
      }
    >
      {visible && !canLoad && (
        <Text accessibilityLiveRegion="polite" tone="secondary">
          {t(offline ? 'networkRequired' : 'reconnecting')}
        </Text>
      )}
      {canLoad && directory.loading && !directory.value && (
        <ActivityIndicator accessibilityLabel={t('loading')} />
      )}
      {!!directory.error && (
        <Text accessibilityLiveRegion="polite" tone="danger">
          {t(failureTitle(directory.error))}
        </Text>
      )}
      {!directory.loading && directory.value && instances.length === 0 && (
        <EmptyState title={t('noSpeech')} />
      )}
      {instances.length > 0 && (instances.length > 1 || !service) && (
        <Group title={service ? t('voiceSelection') : t('chooseSpeechService')}>
          {instances.map((name) => (
            <Row
              key={name}
              title={name}
              checked={service?.namespace === name}
              disabled={busy || directory.loading}
              onPress={() =>
                void run(async () => {
                  await stop();
                  await native.selectSpeech(generation, name);
                  setRequested(undefined);
                  setDraft(undefined);
                  setNotice(undefined);
                  directory.refresh();
                })
              }
            />
          ))}
        </Group>
      )}
      {service && selection && (
        <>
          <View style={{ alignItems: 'center', gap: space.regular, paddingVertical: space.wide }}>
            <SampleAvatar visible={visible && !panel} playing={!!playing} />
            {canRead ? (
              <Action
                label={playing ? t('stopPreview') : t('testVoice')}
                icon={playing ? Square : Play}
                tone={selection.canSave ? 'surface' : 'primary'}
                disabled={disabled}
                onPress={() => preview(playing ?? selection.voice)}
              />
            ) : (
              <Text tone="secondary" style={{ textAlign: 'center' }}>
                {hint && t(hint)}
              </Text>
            )}
          </View>
          {canRead && (
            <Group>
              <Row
                icon={AudioLines}
                title={t('voice')}
                detail={titles.get(selection.voice) ?? selection.voice}
                disclosure
                disabled={disabled}
                onPress={() => openPanel('voices')}
              />
              {selection.speed !== null && (
                <Row
                  icon={Gauge}
                  title={t('speakingSpeed')}
                  detail={
                    selection.speed === 1
                      ? t('normalSpeed')
                      : t('speedValue', { speed: selection.speed })
                  }
                  disclosure
                  disabled={disabled}
                  onPress={() => openPanel('speed')}
                />
              )}
            </Group>
          )}
          {selection.changed && (
            <Text variant="detail" tone="secondary" style={{ paddingHorizontal: space.small }}>
              {selection.canSave
                ? t('sharedVoice')
                : t('activeVoice', { voice: titles.get(service.voice) ?? service.voice })}
            </Text>
          )}
          <Group>
            <Row
              title={t('speechProvider')}
              icon={SlidersHorizontal}
              detail={canRead && !canDictate ? t('readAloudOnly') : undefined}
              disclosure
              onPress={() => openPanel('service')}
            />
          </Group>
          {panel === 'voices' && (
            <VoiceChoices
              service={service}
              titles={titles}
              selected={selection.voice}
              playing={playing}
              busy={disabled}
              choose={(voice) => choose({ voice })}
              preview={preview}
              dismiss={closePanel}
            />
          )}
          {panel === 'speed' && selection.speed !== null && (
            <SpeakingSpeed
              current={selection.speed}
              choose={(speed) => choose({ speed })}
              dismiss={closePanel}
            />
          )}
          {panel === 'service' && <SpeechDetails service={service} dismiss={closePanel} />}
        </>
      )}
      {(pendingRevision || notice) && (
        <Text
          accessibilityLiveRegion="polite"
          tone={pendingRevision || notice === 'saved' ? 'secondary' : 'danger'}
        >
          {pendingRevision ? t('applying') : notice && t(notice)}
        </Text>
      )}
    </Page>
  );
}
