import { homieBridge } from '@/bridge/client';
import { type DraftUploads, removeUploads } from '@/bridge/draftUploads';
import type {
  BotHistoryInput,
  BotPatchInput,
  BotSpawnInput,
  BotsSnapshot,
  BotTalkInput,
  BotThreadSnapshot,
  ChatHistoryInput,
  ChatSnapshot,
  ExtensionsSnapshot,
  ExtensionToggleInput,
  MachineSnapshot,
  OracleSnapshot,
  SendMessageInput,
} from '@/bridge/generated';
import { sameSession } from '@/bridge/machineScope';

export type HomieSurfaceKind = 'panel' | 'pet' | 'pet-tray' | 'pet-bubble';

export interface SessionState extends DraftUploads {
  machine: MachineSnapshot;
  surface: HomieSurfaceKind;
  chat: ChatSnapshot;
  bots: BotsSnapshot;
  botThread: BotThreadSnapshot | null;
  oracle: OracleSnapshot;
  extensions: ExtensionsSnapshot;
}

export interface SessionActions {
  sendMessage: (input: SendMessageInput) => Promise<ChatSnapshot>;
  cancelTurn: (turnId?: number | null) => Promise<void>;
  loadHistory: (input: ChatHistoryInput) => Promise<ChatSnapshot>;

  openBot: (botId: string | null) => Promise<BotThreadSnapshot | null>;
  loadBotHistory: (input: BotHistoryInput) => Promise<BotThreadSnapshot>;
  spawnBot: (input: BotSpawnInput) => Promise<BotThreadSnapshot>;
  talkBot: (input: BotTalkInput) => Promise<BotsSnapshot>;
  patchBot: (input: BotPatchInput) => Promise<BotThreadSnapshot>;
  summarizeBotProfile: (botId: string) => Promise<BotThreadSnapshot>;
  stopBot: (botId: string) => Promise<BotsSnapshot>;
  closeBot: (botId: string) => Promise<BotsSnapshot>;

  refreshOracle: () => Promise<OracleSnapshot>;
  applyOracle: (machine: MachineSnapshot, oracle: OracleSnapshot) => void;

  refreshExtensions: () => Promise<ExtensionsSnapshot>;
  toggleExtension: (input: ExtensionToggleInput) => Promise<ExtensionsSnapshot>;
  reloadExtension: (id: string) => Promise<ExtensionsSnapshot>;
  removeExtension: (id: string) => Promise<ExtensionsSnapshot>;
}

function latestMessageId(chat: ChatSnapshot) {
  return chat.messages.reduce((latest, message) => Math.max(latest, message.eventId ?? 0), 0);
}

export function sessionActions(
  get: () => SessionState,
  set: (update: (current: SessionState) => Partial<SessionState>) => void,
): SessionActions {
  // Replies can arrive after a switch, reconnect or a newer live snapshot.
  // A stale response completes its own promise but cannot mutate the new session.
  async function applyResult<T>(
    request: Promise<T>,
    change: (result: T, current: SessionState) => Partial<SessionState>,
  ): Promise<T> {
    const { machine } = get();
    const result = await request;
    set((current) => (sameSession(machine, current.machine) ? change(result, current) : current));
    return result;
  }

  return {
    sendMessage: (input) =>
      applyResult(homieBridge.sendMessage(input), (chat, current) => {
        const updates = input.uploadIds.length ? removeUploads(current, input.uploadIds) : {};
        if (
          current.surface !== 'panel' ||
          current.chat.messages.length > chat.messages.length ||
          latestMessageId(current.chat) > latestMessageId(chat)
        )
          return updates;
        return { ...updates, chat };
      }),
    cancelTurn: (turnId) => homieBridge.cancelTurn(turnId),
    loadHistory: (input) => applyResult(homieBridge.loadHistory(input), (chat) => ({ chat })),

    openBot: (botId) =>
      applyResult(homieBridge.openBot(botId), (botThread, current) =>
        botId !== null && !botThread ? current : { botThread },
      ),
    loadBotHistory: (input) =>
      applyResult(homieBridge.loadBotHistory(input), (botThread) => ({ botThread })),
    spawnBot: (input) =>
      applyResult(homieBridge.spawnBot(input), (botThread, current) => ({
        ...(input.uploadIds.length ? removeUploads(current, input.uploadIds) : {}),
        botThread,
      })),
    talkBot: (input) =>
      applyResult(homieBridge.talkBot(input), (bots, current) => ({
        ...(input.uploadIds.length ? removeUploads(current, input.uploadIds) : {}),
        bots,
      })),
    patchBot: (input) => applyResult(homieBridge.patchBot(input), (botThread) => ({ botThread })),
    summarizeBotProfile: (botId) =>
      applyResult(homieBridge.summarizeBotProfile(botId), (botThread) => ({ botThread })),
    stopBot: (botId) => applyResult(homieBridge.stopBot(botId), (bots) => ({ bots })),
    closeBot: (botId) => applyResult(homieBridge.closeBot(botId), (bots) => ({ bots })),

    refreshOracle: () => {
      const previous = get().oracle;
      return applyResult(homieBridge.getOracleSnapshot(), (oracle, current) =>
        previous === current.oracle ? { oracle } : current,
      );
    },
    applyOracle: (machine, oracle) =>
      set((current) => (sameSession(machine, current.machine) ? { oracle } : current)),

    refreshExtensions: () =>
      applyResult(homieBridge.refreshExtensions(), (extensions) => ({ extensions })),
    toggleExtension: (input) =>
      applyResult(homieBridge.toggleExtension(input), (extensions) => ({ extensions })),
    reloadExtension: (id) =>
      applyResult(homieBridge.reloadExtension(id), (extensions) => ({ extensions })),
    removeExtension: (id) =>
      applyResult(homieBridge.removeExtension(id), (extensions) => ({ extensions })),
  };
}
