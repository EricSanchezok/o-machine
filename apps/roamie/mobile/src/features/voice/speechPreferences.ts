// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { directoryLabels } from '../../bridge/directoryLabels';
import type { SpeechProfile, SpeechState } from '../../bridge/types';
import type { Language, MessageKey } from '../../i18n/locale';

export type SpeechDraft = {
  namespace: string;
  provider: string;
  model: string;
  voice?: string;
  speed?: number;
};

export function voiceName(service: SpeechProfile, voice: string, language: Language) {
  const names = service.voice_labels[language];
  return names && Object.hasOwn(names, voice) ? names[voice] : voice;
}

// Disambiguate before filtering, so search and the confirmation sheet always
// describe the same voice. A provider may use the speaker's name as its ID.
export function voiceTitles(service: SpeechProfile, language: Language) {
  const names = new Map(service.voices.map((id) => [id, voiceName(service, id, language)]));
  return directoryLabels(names, { useIdAsName: true });
}

export function matchingVoices(service: SpeechProfile, language: Language, query: string) {
  const search = query.trim().toLowerCase();
  if (!search) return service.voices;
  return service.voices.filter((voice) =>
    [voice, voiceName(service, voice, language)].some((name) =>
      name.toLowerCase().includes(search),
    ),
  );
}

// Retain only explicit edits on refresh. A concurrent change to an untouched
// field stays visible, and an edit cannot follow a new model or installation.
export function speechPreferences(service: SpeechProfile, draft?: SpeechDraft) {
  const target = {
    namespace: service.namespace,
    provider: service.synthesis_provider,
    model: service.synthesis_model,
  };
  const matches =
    draft?.namespace === target.namespace &&
    draft.provider === target.provider &&
    draft.model === target.model;
  const applying = service.saved_revision != null && service.saved_revision !== service.revision;
  const currentVoice = applying ? (service.saved_voice ?? service.voice) : service.voice;
  const currentSpeed = applying
    ? (service.saved_synthesis_speed ?? service.synthesis_speed)
    : service.synthesis_speed;
  const voice =
    matches && !applying && draft.voice && service.voices.includes(draft.voice)
      ? draft.voice
      : currentVoice;
  const speed =
    matches && !applying && currentSpeed != null ? (draft.speed ?? currentSpeed) : currentSpeed;
  const changed = voice !== currentVoice || speed !== currentSpeed;
  const canSave =
    changed &&
    !applying &&
    service.saved_revision != null &&
    service.synthesis_state === 'configured';
  return {
    voice,
    speed,
    changed,
    applying,
    canSave,
    edits: {
      ...target,
      voice: voice === currentVoice ? undefined : voice,
      speed: speed !== currentSpeed ? (speed ?? undefined) : undefined,
    },
  };
}

export function speedChoices(current: number) {
  return [...new Set([0.75, 0.9, 1, 1.15, 1.25, 1.5, 2, current])].sort((a, b) => a - b);
}

export const speechStateLabel = {
  configured: 'readiness',
  disabled: 'speechOff',
  missing_credential: 'speechNeedsKey',
  invalid_configuration: 'speechNeedsSetup',
} satisfies Record<SpeechState, MessageKey>;

export function unavailableSpeechHint(service: SpeechProfile) {
  const { recognition_state: recognition, synthesis_state: synthesis } = service;
  if (synthesis === 'configured') return;
  if (recognition === 'configured') return 'dictationOnly';
  if (synthesis === 'disabled' && recognition === 'disabled') return 'speechOffHint';
  return speechStateLabel[synthesis === 'disabled' ? recognition : synthesis];
}
