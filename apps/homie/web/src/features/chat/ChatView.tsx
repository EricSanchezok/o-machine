import { AnimatePresence, motion } from 'motion/react';
import { type FormEvent, useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError, homieBridge } from '@/bridge/client';
import type { ChatMessage, ChatPart } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { ChatIcon, CloseIcon, FolderOpenIcon, SearchIcon } from '@/design/icons';
import { SPRING_FLUID } from '@/design/motion';
import { IconButton, Input } from '@/design/primitives';
import { AnswerDestination, type ReplyEditor } from '@/features/answers/MessageAnswer';
import { ChatComposer } from '@/features/chat/ChatComposer';
import { AttachmentLibrary } from '@/features/chat/library/AttachmentLibrary';
import {
  type ChatReplyTarget,
  MessageStream,
  type MessageStreamHandle,
} from '@/features/chat/MessageStream';
import { MachineConnectForm } from '@/features/machines/MachineConnectForm';

function messagePreviewText(msg: ChatMessage): string {
  return msg.parts
    .filter((p): p is Extract<ChatPart, { type: 'text' }> => p.type === 'text')
    .map((p) => p.text)
    .join(' ')
    .trim();
}

export function ChatView() {
  const hydrated = useHomieStore((s) => s.hydrated);
  const panelFrontmost = useHomieStore((s) => s.panelFrontmost);
  const connection = useHomieStore((s) => s.machine.connection);
  const activeMachine = useHomieStore((s) => s.machine.activeMachine);
  const session = useHomieStore((s) => s.machine.session);
  const editor = useRef<ReplyEditor>(null);
  const destination = useMemo(() => ({ thread: 'main', editor }), []);
  const msgCount = useHomieStore((s) => s.chat.messages.length);
  const unreadCount = useHomieStore((s) => s.avatar.unreadCount);
  const dismissAvatarBubble = useHomieStore((s) => s.dismissAvatarBubble);

  const canBrowse = useHomieStore(
    (s) =>
      s.machine.session !== undefined &&
      s.machine.connection === 'connected' &&
      s.machine.machines.some((m) => m.active && m.planes.control),
  );
  const stream = useRef<MessageStreamHandle>(null);
  const [libraryOpen, setLibraryOpen] = useState(false);
  const [searchOpen, setSearchOpen] = useState(false);
  const [query, setQuery] = useState('');
  const [matches, setMatches] = useState<ChatMessage[] | null>(null);
  const [searching, setSearching] = useState(false);
  const [replyTarget, setReplyTarget] = useState<ChatReplyTarget | null>(null);

  // Clear search and draft reply target whenever the active O-Machine switches.
  useEffect(() => {
    void activeMachine;
    setSearchOpen(false);
    setQuery('');
    setMatches(null);
    setReplyTarget(null);
    setLibraryOpen(false);
  }, [activeMachine]);

  useEffect(() => {
    if (!canBrowse) setLibraryOpen(false);
  }, [canBrowse]);

  // Clear pending Pet unread indicator ONLY when Panel is actually focused and viewing Chat.
  useEffect(() => {
    if (panelFrontmost && unreadCount > 0 && document.hasFocus()) {
      void dismissAvatarBubble();
    }
    function handleWindowFocus() {
      const state = useHomieStore.getState();
      if (state.panelFrontmost && state.avatar.unreadCount > 0) {
        void state.dismissAvatarBubble();
      }
    }
    window.addEventListener('focus', handleWindowFocus);
    return () => window.removeEventListener('focus', handleWindowFocus);
  }, [panelFrontmost, unreadCount, dismissAvatarBubble]);

  // Bind Cmd/Ctrl+F inside Chat to open borderless inline timeline search.
  // Listen in capture phase so Escape consumes the keystroke before PanelSurface's hide handler.
  useEffect(() => {
    if (libraryOpen) return;
    function onKeyDown(ev: KeyboardEvent) {
      if ((ev.metaKey || ev.ctrlKey) && ev.key.toLowerCase() === 'f') {
        ev.preventDefault();
        setSearchOpen(true);
      } else if (ev.key === 'Escape' && searchOpen) {
        ev.preventDefault();
        ev.stopPropagation();
        setSearchOpen(false);
        setMatches(null);
        setQuery('');
      }
    }
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [searchOpen, libraryOpen]);

  const handleClearReply = useCallback(() => setReplyTarget(null), []);

  async function handleSearch(ev: FormEvent) {
    ev.preventDefault();
    const q = query.trim();
    if (!q) {
      setMatches(null);
      return;
    }
    setSearching(true);
    try {
      const res = await homieBridge.searchHistory({ query: q, limit: 25 });
      setMatches(res.matches);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setSearching(false);
    }
  }

  // Avoid flashing the unpaired onboarding card before initial store hydration finishes.
  if (!hydrated) {
    return null;
  }

  // Serene zero-fluff onboarding when unpaired with no messages.
  if (connection === 'unpaired' && msgCount === 0) {
    return (
      <div className="flex h-full flex-col items-center justify-center px-8 pb-10">
        <div className="w-full max-w-xs space-y-5 text-center">
          <div className="mx-auto flex h-12 w-12 items-center justify-center rounded-pill bg-accent-wash text-accent">
            <ChatIcon className="h-6 w-6" />
          </div>
          <p className="text-md font-medium text-primary">连接你的 O-Machine</p>
          <div className="rounded-lg bg-floating p-3.5 text-left shadow-float">
            <MachineConnectForm />
          </div>
        </div>
      </div>
    );
  }

  return (
    <div className="flex h-full flex-col">
      <AnimatePresence initial={false}>
        {searchOpen ? (
          <motion.div
            key="chat-search"
            initial={{ opacity: 0, height: 0 }}
            animate={{ opacity: 1, height: 'auto' }}
            exit={{ opacity: 0, height: 0 }}
            transition={SPRING_FLUID}
            className="shrink-0 overflow-hidden px-5 pb-2"
          >
            <form onSubmit={handleSearch} className="flex items-center gap-1.5">
              <div className="relative flex-1">
                <SearchIcon className="pointer-events-none absolute top-1/2 left-3 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
                <Input
                  autoFocus
                  value={query}
                  onChange={(ev) => setQuery(ev.target.value)}
                  placeholder="搜索历史…"
                  disabled={searching}
                  className="h-8 rounded-pill pl-8 text-xs"
                />
              </div>
              {canBrowse && (
                <IconButton
                  label="搜索资料空间"
                  tooltipSide="bottom"
                  onClick={() => setLibraryOpen(true)}
                >
                  <FolderOpenIcon className="size-4" />
                </IconButton>
              )}
              <IconButton
                label="关闭搜索"
                tooltipSide="bottom"
                onClick={() => {
                  setSearchOpen(false);
                  setMatches(null);
                  setQuery('');
                }}
              >
                <CloseIcon className="h-3.5 w-3.5" />
              </IconButton>
            </form>

            {matches !== null ? (
              <div className="homie-scroll mt-2 max-h-40 space-y-1 overflow-y-auto rounded-md bg-floating p-2 shadow-float">
                {matches.length === 0 ? (
                  <p className="py-3 text-center text-xs text-muted">无匹配消息</p>
                ) : (
                  matches.map((m) => (
                    <div key={m.id} className="rounded-sm bg-wash px-3 py-1.5 text-xs text-primary">
                      <p className="line-clamp-2">{messagePreviewText(m)}</p>
                    </div>
                  ))
                )}
              </div>
            ) : null}
          </motion.div>
        ) : null}
      </AnimatePresence>

      <AnswerDestination value={destination}>
        <MessageStream ref={stream} onReply={setReplyTarget} />
      </AnswerDestination>
      <ChatComposer
        ref={editor}
        replyTarget={replyTarget}
        onClearReplyTarget={handleClearReply}
        onOpenLibrary={canBrowse ? () => setLibraryOpen(true) : undefined}
      />
      {libraryOpen && session && canBrowse && (
        <AttachmentLibrary
          key={session}
          session={session}
          close={() => setLibraryOpen(false)}
          locate={(eventId) => stream.current?.locate(eventId) ?? false}
        />
      )}
    </div>
  );
}
