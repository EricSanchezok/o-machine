import { Send, Sparkles, Square } from 'lucide-react';
import { type FormEvent, useState } from 'react';
import { toast } from 'sonner';
import { Streamdown } from 'streamdown';
import { homieBridge } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';
import { Badge, Button, Card, EmptyState, Input, ScrollArea } from '@/design/primitives';

export function ChatView() {
  const chat = useHomieStore((s) => s.chat);
  const [draft, setDraft] = useState('');

  async function handleSubmit(ev: FormEvent) {
    ev.preventDefault();
    const text = draft.trim();
    if (!text) return;
    try {
      await homieBridge.sendMessage({ text, attachmentPaths: [], urgent: false });
      setDraft('');
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Phase 0 scaffold placeholder.';
      toast.info('Chat transport lands in Phase 1', { description: message });
    }
  }

  return (
    <div className="flex h-full flex-col gap-3">
      <ScrollArea className="min-h-0 flex-1" viewportClassName="space-y-2.5 pr-1">
        {chat.messages.length === 0 ? (
          <EmptyState
            icon={<Sparkles className="h-5 w-5" />}
            title="Start talking with Homie"
            description="Your dedicated desktop channel syncs directly with O-Machine Foreground in Phase 1."
          />
        ) : (
          chat.messages.map((msg) => (
            <Card
              key={msg.id}
              className={
                msg.role === 'user' ? 'ml-6 border-border-strong bg-subtle' : 'mr-4 bg-elevated'
              }
            >
              <div className="mb-1.5 flex items-center justify-between gap-2">
                <Badge tone={msg.role === 'assistant' ? 'accent' : 'neutral'}>{msg.role}</Badge>
                {msg.pending ? <span className="text-xs text-muted">Sending...</span> : null}
              </div>
              <div className="space-y-1.5 text-sm leading-relaxed text-primary">
                {msg.parts.map((part) =>
                  part.type === 'text' ? (
                    <Streamdown
                      key={`${msg.id}-text-${part.text.length}-${part.text.slice(0, 16)}`}
                    >
                      {part.text}
                    </Streamdown>
                  ) : (
                    <Badge key={`${msg.id}-blob-${part.blobId}`} tone="neutral">
                      {part.name ?? part.blobId}
                    </Badge>
                  ),
                )}
              </div>
            </Card>
          ))
        )}
      </ScrollArea>

      <form
        onSubmit={handleSubmit}
        className="flex items-center gap-2 border-t border-border-subtle pt-2.5"
      >
        <Input
          value={draft}
          onChange={(ev) => setDraft(ev.target.value)}
          placeholder="Say hi to Homie... (Cmd+K for commands)"
          aria-label="Message Homie"
        />
        {chat.stream.active ? (
          <Button
            variant="danger"
            size="md"
            onClick={() => void homieBridge.cancelTurn()}
            aria-label="Stop generation"
          >
            <Square className="h-3.5 w-3.5" />
          </Button>
        ) : (
          <Button variant="primary" size="md" type="submit" aria-label="Send message">
            <Send className="h-3.5 w-3.5" />
          </Button>
        )}
      </form>
    </div>
  );
}
