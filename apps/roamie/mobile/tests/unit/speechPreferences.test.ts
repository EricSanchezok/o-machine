// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import type { SpeechProfile } from '../../src/bridge/types';
import {
  matchingVoices,
  speechPreferences,
  speedChoices,
  unavailableSpeechHint,
  voiceName,
  voiceTitles,
} from '../../src/features/voice/speechPreferences';

const service: SpeechProfile = {
  namespace: 'studio',
  revision: '9007199254740993',
  saved_revision: '9007199254740993',
  recognition_provider: '',
  recognition_model: '',
  recognition_state: 'disabled',
  synthesis_state: 'configured',
  synthesis_provider: 'Compatible',
  synthesis_model: 'local',
  voice: 'First',
  voices: ['First', 'Second', 'New speaker', 'constructor'],
  voice_labels: { 'zh-Hans': { First: '轻风', Second: '远山' } },
  synthesis_speed: 1,
  saved_synthesis_speed: 1,
  saved_voice: 'First',
};

test('voice search uses localized names and stable IDs without sorting or dropping custom speakers', () => {
  assert.equal(voiceName(service, 'First', 'zh-Hans'), '轻风');
  assert.equal(voiceName(service, 'First', 'en'), 'First');
  assert.equal(voiceName(service, 'constructor', 'zh-Hans'), 'constructor');
  assert.deepEqual(matchingVoices(service, 'zh-Hans', '  '), service.voices);
  assert.deepEqual(matchingVoices(service, 'zh-Hans', '山'), ['Second']);
  assert.deepEqual(matchingVoices(service, 'zh-Hans', ' SeCONd '), ['Second']);
  assert.deepEqual(matchingVoices(service, 'en', 'speaker'), ['New speaker']);
  assert.deepEqual(matchingVoices(service, 'en', 'other'), []);
});

test('editing speed keeps a simultaneous change to the shared voice, and vice versa', () => {
  const { edits } = speechPreferences(service);
  const refreshed = { ...service, voice: 'Second', saved_voice: 'Second' };
  const faster = speechPreferences(refreshed, { ...edits, speed: 1.125 });
  assert.equal(faster.voice, 'Second');
  assert.equal(faster.edits.voice, undefined);
  assert.equal(faster.canSave, true);
  assert.deepEqual(speedChoices(faster.speed ?? 0), [0.75, 0.9, 1, 1.125, 1.15, 1.25, 1.5, 2]);
  const voice = speechPreferences(
    { ...service, synthesis_speed: 0.9, saved_synthesis_speed: 0.9 },
    { ...edits, voice: 'Second' },
  );
  assert.equal(voice.speed, 0.9);
  assert.equal(voice.edits.speed, undefined);
  assert.equal(voice.canSave, true);
  assert.equal(speechPreferences(refreshed, voice.edits).changed, false);
});

test('drafts cannot follow a switch of service, provider, model or available controls', () => {
  const draft = { ...speechPreferences(service).edits, voice: 'Second', speed: 0.9 };
  for (const overrides of [
    { namespace: 'other' },
    { synthesis_provider: 'another provider' },
    { synthesis_model: 'new model' },
    { voices: ['First'], synthesis_speed: null, saved_synthesis_speed: null },
  ]) {
    const selection = speechPreferences({ ...service, ...overrides }, draft);
    assert.equal(selection.changed, false);
    assert.equal(selection.canSave, false);
    assert.equal(selection.voice, 'First');
  }
  const external = speechPreferences({ ...service, saved_revision: null }, draft);
  assert.equal(external.changed, true);
  assert.equal(external.canSave, false);
  const pending = speechPreferences(
    { ...service, saved_revision: '9007199254740994', saved_voice: 'New speaker' },
    draft,
  );
  assert.equal(pending.applying, true);
  assert.equal(pending.voice, 'New speaker');
  assert.equal(pending.canSave, false);
});

test('partial services distinguish deliberate choices from missing setup', () => {
  assert.equal(unavailableSpeechHint(service), undefined);
  const off = { ...service, synthesis_state: 'disabled' } as const;
  assert.equal(unavailableSpeechHint(off), 'speechOffHint');
  assert.equal(unavailableSpeechHint({ ...off, recognition_state: 'configured' }), 'dictationOnly');
  assert.equal(
    unavailableSpeechHint({ ...off, recognition_state: 'missing_credential' }),
    'speechNeedsKey',
  );
  assert.equal(
    unavailableSpeechHint({ ...off, synthesis_state: 'invalid_configuration' }),
    'speechNeedsSetup',
  );
});

test('voice labels are stable across filtering, including provider names and duplicate translations', () => {
  const profile = { ...service, voice_labels: { 'zh-Hans': { First: '轻风', Second: '轻风' } } };
  const titles = voiceTitles(profile, 'zh-Hans');
  assert.equal(titles.get('New speaker'), 'New speaker');
  assert.equal(titles.get('First'), '轻风 · First');
  assert.equal(titles.get('Second'), '轻风 · Second');
  assert.deepEqual(matchingVoices(profile, 'zh-Hans', 'second'), ['Second']);
});
