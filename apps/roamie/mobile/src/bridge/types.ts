// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// Decimal identifiers stay strings, including 128-bit editor revisions.
export type Pairing = {
  instance_id: string;
  display_name: string;
  machine_id: string;
  source_id: string;
  control: boolean;
  blocked_outbox_count: number | null;
};
export type Machine = Pairing & { label: string };
export type PairingPreview = { id: string; machine_id: string; expires_at_ms: number };
export type Connection = 'disconnected' | 'connecting' | 'connected' | 'reconnecting';
export type BlobInfo = { blob_id: string; mime: string; name: string | null };
export type AttachmentCategory = 'photo' | 'document' | 'other';
export type AttachmentPosition = { event_id: string; part_index: number };
export type LibraryItem = { position: AttachmentPosition; created_at_ms: number; blob: BlobInfo };
export type AttachmentQuery = {
  category: AttachmentCategory | null;
  search: string;
  after: AttachmentPosition | null;
};
export type AttachmentPage = { items: LibraryItem[]; next: AttachmentPosition | null };
export type Part =
  | { kind: 'text'; text: string }
  | { kind: 'blob'; blob: BlobInfo }
  | { kind: 'presentation'; document_id: string }
  | { kind: 'unsupported' };
export type Message = {
  event_id: string;
  local_message_id: string | null;
  reply_to: string | null;
  role: 'assistant' | 'user';
  parts: Part[];
  created_at_ms: number;
  interrupted: boolean;
};
export type Delivery = 'queued' | 'sending' | 'outcome_unknown' | 'rejected' | 'acknowledged';
export type DraftAttachment =
  { state: 'staged'; attachment_id: string } | { state: 'uploaded'; blob: BlobInfo };
type Content = { text: string; attachments: DraftAttachment[] };
export type Draft = {
  revision: string;
  text: string;
  replyTo: string | null;
  awaitingReceipt: boolean;
};
export type PendingFile = { name: string | null; mime: string; size_bytes: number };
export type Pending = {
  staged_files: Record<string, PendingFile>;
  message: { local_message_id: string; content: Content; reply_to: string | null };
  delivery: { state: Delivery };
};
export type Phase = 'running' | 'staged' | 'succeeded' | 'failed';
export type Turn = {
  turn_id: string;
  trigger_event_ids: string[];
  has_other_triggers: boolean;
  steps: Phase[];
  steps_truncated: boolean;
  failed: boolean;
};
export type Upload = {
  message: string;
  attachment: string;
  bytes: number;
  total: number;
  error: string | null;
};
export type VoiceStage = 'idle' | 'listening' | 'transcribing' | 'waiting' | 'speaking';
export type Session = {
  generation: string;
  revision: number;
  environment: {
    network: 'online' | 'offline' | 'unknown';
    data: Connection;
    signal: Connection;
    planes: { data: boolean; control: boolean };
    device: { voice: { recognition: string; playback: string; microphone_permitted: boolean } };
  };
  messages: Message[];
  history: {
    oldest_loaded_event_id: string | null;
    earlier_page: { before: string | null } | null;
    synchronization: 'pending' | 'catching_up' | 'current';
  };
  turns: Turn[];
  cancellable_turn_ids: string[];
  pending: Pending[];
  voice: {
    mode: 'hands_free' | 'push_to_talk' | null;
    playback: { state: 'playing' | 'idle' };
    capture: { state: 'idle' | 'staging_audio' } | { state: 'listening'; speech_detected: boolean };
  };
  avatar: VoiceStage;
};
export type Bot = {
  bot_id: string;
  name: string;
  status: 'idle' | 'running' | 'closed' | 'cancelled' | 'failed';
  status_note: string | null;
  updated_at_ms: number;
};
export type BotTarget = Pick<Bot, 'bot_id' | 'name' | 'status'>;
export type BotCursor = { updated_at: number; id: string };
export type BotDirectoryPage = { items: Bot[]; cursor: BotCursor | null };
export type Step =
  | { kind: 'thinking'; event_id: string | null }
  | {
      kind: 'capability';
      name: string | null;
      phase: Phase | null;
      elapsed_ms: number | null;
      call_event_id: string | null;
      result_event_id: string | null;
    };
export type BotRow =
  | {
      kind: 'message';
      event_id: string;
      created_at_ms: number;
      origin:
        | 'this_device'
        | 'foreground'
        | 'other_bot'
        | 'other_source'
        | 'extension'
        | 'assistant';
      parts: Part[];
      interrupted: boolean;
    }
  | { kind: 'process'; first_event_id: string | null; interrupted: boolean; steps: Step[] };
export type Timeline = {
  generation: string;
  bot_id: string;
  next_before: string | null;
  rows: BotRow[];
  preview: { turn_id: string; text: string; truncated: boolean; failed: boolean } | null;
};
// Native owns the system link. References only compare and replace the local selection.
export type ProgressStatus = {
  reference: string;
  pairing: string;
  bot_id: string | null;
  observed_at_ms: number;
  expires_at_ms: number;
  running: boolean;
};
export type Home = {
  progress: ProgressStatus | null;
  machines: Machine[];
  active: string | null;
  session: Session | null;
  bots: Bot[];
  uploads: Upload[];
  failure: string | null;
};
export type ActiveHome = Home & { active: string; session: Session; machine: Machine };
export type LocalFile = { id: string; name: string; mime: string; bytes: number; photo: boolean };
export type Service = { namespace: string; interface: string; actions: string[] };
export type Channel = { source_id: string; online: boolean; last_event_at_ms: number | null };
export type ExternalEntry =
  | { kind: 'pair'; id: string }
  | { kind: 'share'; id: string; files: LocalFile[]; text: string }
  | { kind: 'notification' | 'progress'; id: string }
  | { kind: 'unavailable' };
export type VerifiedDestination =
  | { kind: 'confirmed'; pairing: string }
  | { kind: 'main'; pairing: string; generation: string }
  | { kind: 'reply'; pairing: string; generation: string; event_id: string }
  | ({ kind: 'bot'; pairing: string; generation: string } & Bot);

export type DevicePreferences = {
  language: 'system' | 'en' | 'zh-Hans';
  appearance: 'system' | 'light' | 'dark';
  voiceInput: 'dictation' | 'audio_message';
};
export type AudioState = {
  level: number;
  inputLevel?: number;
  callGeneration?: string;
  muted: boolean;
  previewOwner?: string;
  recordingId?: string;
  elapsedMs?: number;
  limitMs?: number;
  playing?: boolean;
  notice?: 'recognition' | 'playback';
  route: string;
  routes: { id: string; name: string }[];
};
export type AudioEvent = AudioState & {
  interruptedRecording?: string;
  error?: string;
};
export type SpeechState =
  'configured' | 'disabled' | 'missing_credential' | 'invalid_configuration';
export type SpeechProfile = {
  namespace: string;
  revision: string;
  recognition_state: SpeechState;
  synthesis_state: SpeechState;
  recognition_provider: string;
  synthesis_provider: string;
  recognition_model: string;
  synthesis_model: string;
  voice: string;
  voices: string[];
  voice_labels: Record<string, Record<string, string>>;
  synthesis_speed: number | null;
  saved_revision: string | null;
  saved_voice: string | null;
  saved_synthesis_speed: number | null;
};
export type SpeechDirectory = { instances: string[]; selected: SpeechProfile | null };
export type SavePreference = <K extends keyof DevicePreferences>(
  name: K,
  value: DevicePreferences[K],
) => Promise<void>;
export type InputSource = 'camera' | 'photo' | 'file';
export type VoiceCommand =
  | 'hands_free'
  | 'dictation'
  | 'audio_message'
  | 'finish_recording'
  | 'cancel_recording'
  | 'stop_preview'
  | 'cancel'
  | 'mute'
  | 'unmute'
  | 'route'
  | 'read'
  | 'stop';
export type BotCommand =
  'open' | 'leave' | 'earlier' | 'latest' | 'rename' | 'stop' | 'close' | 'release';

export type ModelSlot = 'default' | 'bot';
export type ModelSettings = {
  default_model: string;
  bot_model: string | null;
  choices: { model_ids: string[]; route_aliases: string[] };
};
