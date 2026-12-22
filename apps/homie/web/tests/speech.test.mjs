// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import assert from 'node:assert/strict';
import test from 'node:test';
import {
  speechPatch,
  supportsSpeechSetup,
  validSpeechConfig,
  voiceOptions,
} from '../src/features/extensions/views/speech/settings.ts';

const providers = ['recognition', 'synthesis'];
const schema = {
  fields: [
    { key: 'api_key', type: 'string', secret: true, max_len: 512 },
    { key: 'voice', type: 'string', max_len: 128 },
    { key: 'voices', type: 'string_list', max_items: 64 },
    { key: 'synthesis_speed', type: 'number', default: 1, min: 0.25, max: 4 },
    ...providers.flatMap((direction) => [
      { key: `${direction}_provider`, type: 'enum', default: 'dashscope' },
      { key: `${direction}_model`, type: 'string', suggestions: ['stock-model'] },
      { key: `${direction}_base_url`, type: 'string' },
      { key: `${direction}_credential`, type: 'string', secret: true },
    ]),
  ],
};
const config = { extension_id: 'studio', revision: 2, schema, secrets: {}, values: {} };

test('restrict key handling to the managed schema without assuming the instance name', () => {
  const instance = {
    management: 'supervised',
    packageId: 'omachine/speech',
    provides: ['speech@1.1'],
  };
  assert.equal(supportsSpeechSetup(instance), true);
  assert.equal(supportsSpeechSetup({ ...instance, packageId: 'independent/speech' }), false);
  assert.equal(supportsSpeechSetup({ ...instance, management: 'external' }), false);
  assert.equal(validSpeechConfig(config, 'studio'), true);
  assert.equal(validSpeechConfig(config, 'other'), false);
  const fields = schema.fields.map((field) => ({ ...field, secret: false }));
  assert.equal(validSpeechConfig({ ...config, schema: { fields } }, 'studio'), false);
});

test('one key starts the default pair and voice changes never resubmit stored keys', () => {
  assert.deepEqual(speechPatch(config, { api_key: 'sample' }), {
    set: { api_key: 'sample' },
    unset: [],
  });
  const stored = { ...config, secrets: { api_key: { is_set: true } } };
  assert.deepEqual(speechPatch(stored, { api_key: '', voice: 'new-id' }), {
    set: { voice: 'new-id' },
    unset: [],
  });
  assert.deepEqual(speechPatch(stored, { api_key: null }), { set: {}, unset: ['api_key'] });
  const status = {
    revision: 2,
    voices: ['new-id'],
    voice_labels: { 'zh-Hans': { 'new-id': '春风' } },
  };
  assert.deepEqual(voiceOptions(config, {}, status), [{ value: 'new-id', label: '春风 · new-id' }]);
  assert.deepEqual(voiceOptions(config, { synthesis_model: 'different' }, status), []);
  assert.deepEqual(
    voiceOptions(config, { voices: 'North\nSouth\nNorth' }, status).map((x) => x.value),
    ['North', 'South'],
  );
  assert.throws(() => speechPatch(config, { voices: '云'.repeat(43) }));
  assert.throws(() => speechPatch(config, { api_key: 'x'.repeat(513) }));
});

test('explicit synthesis models require a usable voice, independently of dictation', () => {
  const custom = { synthesis_model: 'other-model' };
  assert.throws(() => speechPatch(config, custom));
  assert.deepEqual(speechPatch(config, { ...custom, voice: 'Custom' }).set, {
    ...custom,
    voice: 'Custom',
  });
  assert.deepEqual(speechPatch(config, { ...custom, voices: 'One\nTwo' }).set.voices, [
    'One',
    'Two',
  ]);
  assert.doesNotThrow(() => speechPatch(config, { synthesis_model: 'stock-model' }));
  assert.doesNotThrow(() => speechPatch(config, { recognition_model: 'other-model' }));
  const withVoice = { ...config, values: { ...custom, voice: 'One', voices: ['Two'] } };
  const status = { revision: 2, voice: 'One', voices: ['One', 'Two'] };
  assert.deepEqual(
    voiceOptions(withVoice, {}, status).map((option) => option.value),
    ['One', 'Two'],
  );
  assert.deepEqual(
    voiceOptions(withVoice, {}, { ...status, revision: 1 }).map((option) => option.value),
    ['Two'],
  );
});

test('each compatible credential authorizes exactly the operator-selected base URL', () => {
  const edits = {
    recognition_provider: 'openai-compatible',
    recognition_model: 'asr',
    recognition_base_url: 'https://example.org/v1',
    recognition_credential: 'fixture',
  };
  const { set } = speechPatch(config, edits);
  assert.equal(set.recognition_credential, 'https://example.org/v1 fixture');
  const saved = {
    ...config,
    values: { ...edits },
    secrets: { recognition_credential: { is_set: true } },
  };
  delete saved.values.recognition_credential;
  const change = { recognition_base_url: 'https://example.org/v2' };
  assert.throws(() => speechPatch(saved, change));
  assert.deepEqual(speechPatch(saved, { ...change, recognition_credential: null }), {
    set: change,
    unset: ['recognition_credential'],
  });
  for (const base of [
    'http://127.0.0.1:8100/v1',
    'https://example.org?token=test',
    'https://name@example.org',
  ]) {
    assert.throws(() => speechPatch(config, { ...edits, recognition_base_url: base }));
  }
});

test('a disabled or unused direction retains its settings and cannot send a stale secret', () => {
  const edits = {
    recognition_provider: 'disabled',
    synthesis_provider: 'openai-compatible',
    synthesis_base_url: 'http://127.0.0.1:8100/v1',
    synthesis_model: 'speaker',
    voices: 'First\nSecond',
    synthesis_speed: '1.15',
  };
  const { set } = speechPatch(config, {
    ...edits,
    api_key: 'not-used',
    recognition_credential: 'not-used',
  });
  assert.deepEqual(set, { ...edits, voices: ['First', 'Second'], synthesis_speed: 1.15 });
  assert.throws(() => speechPatch(config, { ...edits, synthesis_speed: '8' }));
  assert.throws(() =>
    speechPatch(config, { ...edits, synthesis_base_url: 'http://127.evil.example/v1' }),
  );
  const partial = { ...config, values: { recognition_provider: 'openai-compatible' } };
  assert.deepEqual(speechPatch(partial, { voice: 'First' }), {
    set: { voice: 'First' },
    unset: [],
  });
});
