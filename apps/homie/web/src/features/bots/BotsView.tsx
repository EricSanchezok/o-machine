import { Bot } from 'lucide-react';
import { useHomieStore } from '@/bridge/store';
import { Badge, Card, EmptyState, ScrollArea, Section } from '@/design/primitives';

export function BotsView() {
  const bots = useHomieStore((s) => s.bots);

  return (
    <ScrollArea className="h-full" viewportClassName="space-y-4 pr-1">
      <Section
        title="Background Specialist Bots"
        description="Foreground delegates heavy tasks to isolated Bots while staying free to chat with you."
        action={
          <Badge tone={bots.runningCount > 0 ? 'accent' : 'neutral'}>
            {bots.runningCount} running
          </Badge>
        }
      >
        {bots.bots.length === 0 ? (
          <EmptyState
            icon={<Bot className="h-5 w-5" />}
            title="No specialist Bots tracked yet"
            description="Live BotStatusChanged and todo progress updates stream here via WS /v1/signal in Phase 1."
          />
        ) : (
          <div className="space-y-2">
            {bots.bots.map((bot) => (
              <Card key={bot.id} className="flex items-center justify-between gap-2">
                <div className="min-w-0">
                  <p className="truncate text-sm font-medium text-primary">{bot.name}</p>
                  {bot.statusNote ? (
                    <p className="truncate text-xs text-muted">{bot.statusNote}</p>
                  ) : null}
                </div>
                <Badge
                  tone={
                    bot.status === 'running' ? 'ok' : bot.status === 'failed' ? 'err' : 'neutral'
                  }
                >
                  {bot.status}
                </Badge>
              </Card>
            ))}
          </div>
        )}
      </Section>
    </ScrollArea>
  );
}
