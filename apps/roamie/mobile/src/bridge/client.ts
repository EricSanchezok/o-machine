// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import { type NativeModule, requireNativeModule } from 'expo';
import type { Request } from './actions';
import type { BotUpdate } from './botReading';
import { labelMachines } from './home';
import type { ServiceOperations } from './services';
import type {
  AudioEvent,
  BotCommand,
  DevicePreferences,
  Draft,
  ExternalEntry,
  Home,
  InputSource,
  LocalFile,
  Pairing,
  PairingPreview,
  VoiceCommand,
} from './types';

type Events = {
  changed: () => void;
  notifications: () => void;
  entry: () => void;
  process: (event: BotUpdate) => void;
  audio: (event: AudioEvent) => void;
};

declare class CoreBridge extends NativeModule<Events> {
  initialize(): Promise<DevicePreferences>;
  readHome(): Promise<string>;
  nextEntry(): Promise<ExternalEntry | null>;
  requestInitialNotifications(): Promise<void>;
  deferNotifications(generation: string): Promise<void>;
  notificationSettings(generation: string): Promise<string>;
  enableNotifications(
    generation: string,
    namespace: string,
    distributor: string | null,
  ): Promise<void>;
  disableNotifications(generation: string): Promise<boolean>;
  updateNotificationPreferences(generation: string, preferences: string): Promise<void>;
  pinProgress(generation: string, bot: string | null, expected: string | null): Promise<boolean>;
  unpinProgress(reference: string): Promise<void>;
  resolveDestination(id: string, open: boolean): Promise<string | null>;
  resolveShare(
    id: string,
    generation: string | null,
    bot: string | null,
    original: boolean,
  ): Promise<void>;
  preference(key: keyof DevicePreferences, value: string): Promise<void>;
  previewPairing(
    source: 'scan' | 'paste' | 'link',
    entry: string | null,
  ): Promise<PairingPreview | null>;
  resolvePairing(id: string, accept: boolean): Promise<void>;
  activate(instance: string): Promise<void>;
  removePairing(instance: string): Promise<void>;
  abandonBlockedOutbox(instance: string, expectedCount: number): Promise<void>;
  mediaCacheBytes(instance: string): Promise<number>;
  clearMediaCache(instance: string): Promise<void>;
  openDraft(instance: string, bot: string | null): Promise<Draft>;
  saveDraft(
    instance: string,
    bot: string | null,
    revision: string,
    text: string,
    replyTo: string | null,
  ): Promise<string>;
  screenAction(generation: string, request: string): Promise<string>;
  bot(
    generation: string,
    bot: string,
    command: BotCommand,
    argument: string,
  ): Promise<string | null>;
  submit(
    generation: string,
    bot: string | null,
    revision: string,
    files: string[],
    references: string,
  ): Promise<void>;
  pick(source: InputSource): Promise<LocalFile[]>;
  releaseFile(id: string): void;
  openFile(
    generation: string,
    kind: 'blob' | 'local',
    id: string,
    mime: string,
    name: string,
  ): Promise<void>;
  exportFile(
    generation: string,
    kind: 'blob' | 'local',
    id: string,
    mime: string,
    name: string,
    action: 'copy' | 'save' | 'share',
  ): Promise<void>;
  locationPermission(): Promise<'undetermined' | 'denied' | 'approximate' | 'precise'>;
  requestMicrophonePermission(): Promise<void>;
  updateRecordingIntent(id: string, active: boolean): void;
  voice(generation: string, command: VoiceCommand, argument: string): Promise<void>;
  speechTarget(generation: string): Promise<string | null>;
  selectSpeech(generation: string, namespace: string | null): Promise<void>;
  previewVoice(
    generation: string,
    owner: string,
    namespace: string,
    voice: string,
    chinese: boolean,
    revision: string,
    synthesisSpeed: number | null,
  ): Promise<void>;
  touchFeedback(kind: 'hold' | 'threshold'): void;
  copyText(text: string): Promise<void>;
  shareDiagnostics(generation: string): Promise<void>;
  openSettings(): void;
  openNotificationSettings(): void;
}

export const native = requireNativeModule<CoreBridge>('RoamieCoreBridge');
export const request: Request = async (generation, action, ...args) =>
  JSON.parse(await native.screenAction(generation, JSON.stringify({ action, ...args[0] })));

export async function service<K extends keyof ServiceOperations>(
  generation: string,
  namespace: string,
  kind: K,
  ...args: ServiceOperations[K][0] extends undefined ? [] : [ServiceOperations[K][0]]
): Promise<ServiceOperations[K][1]> {
  const operation = { kind, ...args[0] };
  return JSON.parse(
    await native.screenAction(
      generation,
      JSON.stringify({ action: 'service', namespace, operation }),
    ),
  );
}

export async function readHome(): Promise<Home> {
  const home: Omit<Home, 'machines'> & { machines: Pairing[] } = JSON.parse(
    await native.readHome(),
  );
  return { ...home, machines: labelMachines(home.machines) };
}

export function observeBot(
  generation: string,
  bot: string,
  opening: string,
  update: (event: BotUpdate) => void,
) {
  return native.addListener('process', (event) => {
    if (event.generation !== generation || event.bot !== bot || event.opening !== opening) return;
    update(event);
  });
}
