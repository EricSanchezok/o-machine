// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import ChevronDown from 'lucide-react-native/icons/chevron-down';
import ChevronUp from 'lucide-react-native/icons/chevron-up';
import Mic from 'lucide-react-native/icons/mic';
import Play from 'lucide-react-native/icons/play';
import Square from 'lucide-react-native/icons/square';
import Volume2 from 'lucide-react-native/icons/volume-2';
import { useState } from 'react';
import { View } from 'react-native';
import type { SpeechProfile } from '../../bridge/types';
import { Action, Row } from '../../design/primitives/Action';
import { Field } from '../../design/primitives/Field';
import { EmptyState } from '../../design/primitives/Page';
import { Sheet } from '../../design/primitives/Sheet';
import { Text } from '../../design/primitives/Text';
import { space } from '../../design/tokens';
import { useLanguage } from '../../i18n/Language';
import { matchingVoices, speechStateLabel, speedChoices } from './speechPreferences';

type SheetProps = { dismiss: () => void };

export function VoiceChoices({
  service,
  titles,
  selected,
  playing,
  busy,
  choose,
  preview,
  dismiss,
}: SheetProps & {
  service: SpeechProfile;
  titles: ReadonlyMap<string, string>;
  selected: string;
  playing?: string;
  busy: boolean;
  choose: (voice: string) => void;
  preview: (voice: string) => void;
}) {
  const { t, language } = useLanguage();
  const [query, setQuery] = useState('');
  const voices = matchingVoices(service, language, query);
  return (
    <Sheet title={t('voice')} dismiss={dismiss}>
      {service.voices.length > 8 && (
        <Field
          label={t('searchVoices')}
          value={query}
          onChangeText={setQuery}
          autoCorrect={false}
          autoCapitalize="none"
          returnKeyType="search"
          clearButtonMode="while-editing"
        />
      )}
      {voices.length === 0 && <EmptyState title={t('noMatchingVoices')} />}
      {voices.map((id) => {
        const name = titles.get(id) ?? id;
        const active = playing === id;
        return (
          <View key={id} style={{ flexDirection: 'row', alignItems: 'center', gap: space.small }}>
            <Row
              title={name}
              checked={selected === id}
              disabled={busy}
              onPress={() => choose(id)}
              style={{ flex: 1 }}
            />
            <Action
              iconOnly
              insetIcon
              tone="surface"
              icon={active ? Square : Play}
              label={active ? t('stopPreview') : t('testCandidate', { voice: name })}
              disabled={busy}
              onPress={() => preview(id)}
            />
          </View>
        );
      })}
    </Sheet>
  );
}

export function SpeakingSpeed({
  current,
  choose,
  dismiss,
}: SheetProps & {
  current: number;
  choose: (speed: number) => void;
}) {
  const { t } = useLanguage();
  return (
    <Sheet title={t('speakingSpeed')} dismiss={dismiss}>
      {speedChoices(current).map((speed) => (
        <Row
          key={speed}
          title={speed === 1 ? t('normalSpeed') : t('speedValue', { speed })}
          checked={speed === current}
          onPress={() => choose(speed)}
        />
      ))}
    </Sheet>
  );
}

export function SpeechDetails({ service, dismiss }: SheetProps & { service: SpeechProfile }) {
  const { t } = useLanguage();
  const [expanded, setExpanded] = useState(false);
  function detail(direction: 'recognition' | 'synthesis') {
    const state = service[`${direction}_state`];
    const provider = service[`${direction}_provider`];
    const model = service[`${direction}_model`];
    return [t(speechStateLabel[state]), expanded && provider, expanded && model]
      .filter(Boolean)
      .join(' · ');
  }
  return (
    <Sheet title={t('speechProvider')} dismiss={dismiss}>
      <Row icon={Mic} title={t('recognitionModel')} detail={detail('recognition')} />
      <Row icon={Volume2} title={t('synthesisModel')} detail={detail('synthesis')} />
      {(service.recognition_model ||
        service.synthesis_model ||
        service.recognition_provider ||
        service.synthesis_provider) && (
        <Row
          title={t('technicalDetails')}
          icon={expanded ? ChevronUp : ChevronDown}
          accessibilityState={{ expanded }}
          onPress={() => setExpanded((value) => !value)}
        />
      )}
      <Text variant="detail" tone="secondary" style={{ paddingHorizontal: space.regular }}>
        {t('manageSpeech')}
      </Text>
    </Sheet>
  );
}
