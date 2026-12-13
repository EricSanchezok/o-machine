import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import type { BotProjectRef } from '@/bridge/generated';
import { useHomieStore } from '@/bridge/store';
import { ConfigIcon, FolderIcon, StopIcon } from '@/design/icons';
import { IconButton } from '@/design/primitives';
import { useBotWorkspaceStore } from '@/features/bots/botWorkspaceStore';
import { useWorkspaceProjects } from '@/features/workspace/projects';

function resolveProjectPillLabel(
  projectRef: BotProjectRef | null,
  projects: ReturnType<typeof useWorkspaceProjects>['projects'],
  multiNode: boolean,
): string | null {
  if (!projectRef) return null;
  const matched = projects.find(
    (p) => p.node === projectRef.node && p.workspaceId === projectRef.workspaceId,
  );
  if (matched) {
    return multiNode ? `${matched.nodeLabel} · ${matched.name}` : matched.name;
  }
  return `${projectRef.workspaceId} · 离线`;
}

/**
 * Title and project pill rendered on the left of `PanelTopBar` while `activeTab === 'bots'`.
 */
export function BotTopBarTitle() {
  const botThread = useHomieStore((s) => s.botThread);
  const bots = useHomieStore((s) => s.bots.bots);
  const mode = useBotWorkspaceStore((s) => s.mode);
  const selectedBotId = useBotWorkspaceStore((s) => s.selectedBotId);
  const draftProject = useBotWorkspaceStore((s) => s.draftProject);
  const setConfigSheetOpen = useBotWorkspaceStore((s) => s.setConfigSheetOpen);
  const { nodes, projects } = useWorkspaceProjects();

  if (mode === 'draft') {
    const pill = resolveProjectPillLabel(draftProject, projects, nodes.length > 1);
    return (
      <div className="flex min-w-0 items-center gap-2">
        <h1 className="truncate text-sm font-semibold text-primary">新分身</h1>
        {pill ? (
          <span className="inline-flex max-w-44 shrink-0 items-center gap-1 rounded-pill bg-wash px-2 py-0.5 text-2xs text-secondary">
            <FolderIcon className="h-3 w-3 shrink-0 text-muted" />
            <span className="truncate">{pill}</span>
          </span>
        ) : null}
      </div>
    );
  }

  const activeDetail = botThread && botThread.detail.id === selectedBotId ? botThread.detail : null;
  const rosterBot = bots.find((b) => b.id === selectedBotId) ?? null;
  const title = activeDetail?.name ?? rosterBot?.name ?? '分身';
  const projectRef = activeDetail?.project ?? rosterBot?.project ?? null;
  const pill = resolveProjectPillLabel(projectRef, projects, nodes.length > 1);

  return (
    <div className="flex min-w-0 items-center gap-2">
      <h1 className="truncate text-sm font-semibold text-primary">{title}</h1>
      {pill ? (
        <button
          type="button"
          onClick={() => setConfigSheetOpen(true)}
          className="inline-flex max-w-44 shrink-0 cursor-pointer items-center gap-1 rounded-pill bg-wash px-2 py-0.5 text-2xs text-secondary transition-colors outline-none hover:bg-wash-hover hover:text-primary"
        >
          <FolderIcon className="h-3 w-3 shrink-0 text-muted" />
          <span className="truncate">{pill}</span>
        </button>
      ) : null}
    </div>
  );
}

/**
 * Right-aligned action controls rendered inside `PanelTopBar` beside `⌘K` while `activeTab === 'bots'`.
 */
export function BotTopBarControls() {
  const botThread = useHomieStore((s) => s.botThread);
  const bots = useHomieStore((s) => s.bots.bots);
  const stopBot = useHomieStore((s) => s.stopBot);
  const mode = useBotWorkspaceStore((s) => s.mode);
  const selectedBotId = useBotWorkspaceStore((s) => s.selectedBotId);
  const configSheetOpen = useBotWorkspaceStore((s) => s.configSheetOpen);
  const setConfigSheetOpen = useBotWorkspaceStore((s) => s.setConfigSheetOpen);

  if (mode !== 'bot' || !selectedBotId) return null;

  const status =
    (botThread && botThread.detail.id === selectedBotId ? botThread.detail.status : null) ??
    bots.find((b) => b.id === selectedBotId)?.status ??
    'idle';
  const running = status === 'running';

  return (
    <div className="flex shrink-0 items-center gap-1">
      {running ? (
        <IconButton
          label="停止当前任务"
          tooltipSide="bottom"
          onClick={() => {
            void stopBot(selectedBotId).catch((err) => toast.error(formatBridgeError(err)));
          }}
          className="h-7 w-7 text-err hover:bg-err-wash hover:text-err"
        >
          <StopIcon className="h-3.5 w-3.5" />
        </IconButton>
      ) : null}
      <IconButton
        label="分身配置"
        tooltipSide="bottom"
        active={configSheetOpen}
        onClick={() => setConfigSheetOpen(!configSheetOpen)}
        className="h-7 w-7"
      >
        <ConfigIcon className="h-3.5 w-3.5" />
      </IconButton>
    </div>
  );
}
