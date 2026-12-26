import { useEffect, useMemo, useRef } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { selectBots, useHomieStore } from '@/bridge/store';
import { BotsIcon, FolderIcon } from '@/design/icons';
import { AnswerDestination, type ReplyEditor } from '@/features/answers/MessageAnswer';
import { useBotWorkspaceStore } from '@/features/bots/botWorkspaceStore';
import { BotComposer } from '@/features/bots/components/BotComposer';
import { BotConfigSheet } from '@/features/bots/components/BotConfigSheet';
import { BotMessageStream } from '@/features/bots/components/BotMessageStream';
import { ProjectDialog } from '@/features/workspace/ProjectDialog';
import { useWorkspaceProjects } from '@/features/workspace/projects';

/**
 * Full-width Codex/Claude-Code style specialist Bot workspace paired with Plan A's single
 * drill-in `BotSidebar` inside `PanelSidebar`.
 */
export function BotsView() {
  const session = useHomieStore((s) => s.machine.session);
  const editor = useRef<ReplyEditor>(null);
  const connection = useHomieStore((s) => s.machine.connection);
  const hydrated = useHomieStore((s) => s.hydrated);
  const bots = useHomieStore(selectBots);
  const botsHydrated = useHomieStore((s) => s.botsHydrated);
  const botThread = useHomieStore((s) => s.botThread);
  const openBot = useHomieStore((s) => s.openBot);
  const refreshOracle = useHomieStore((s) => s.refreshOracle);

  const mode = useBotWorkspaceStore((s) => s.mode);
  const selectedBotId = useBotWorkspaceStore((s) => s.selectedBotId);
  const lastSelectedBotId = useBotWorkspaceStore((s) => s.lastSelectedBotId);
  const draftProject = useBotWorkspaceStore((s) => s.draftProject);
  const configSheetOpen = useBotWorkspaceStore((s) => s.configSheetOpen);
  const projectDialogOpen = useBotWorkspaceStore((s) => s.projectDialogOpen);
  const projectDialogRemoteOnly = useBotWorkspaceStore((s) => s.projectDialogRemoteOnly);
  const editingProject = useBotWorkspaceStore((s) => s.editingProject);
  const selectBot = useBotWorkspaceStore((s) => s.selectBot);
  const startDraft = useBotWorkspaceStore((s) => s.startDraft);
  const setDraftProject = useBotWorkspaceStore((s) => s.setDraftProject);
  const setConfigSheetOpen = useBotWorkspaceStore((s) => s.setConfigSheetOpen);
  const closeProjectDialog = useBotWorkspaceStore((s) => s.closeProjectDialog);

  const { nodes, projects, refresh: refreshProjects } = useWorkspaceProjects();
  const initializedRef = useRef(false);

  useEffect(() => {
    if (connection === 'connected') void refreshOracle().catch(() => {});
  }, [connection, refreshOracle]);

  // Auto-land on the last viewed active Bot, top active Bot, or clean unbound blank draft
  // strictly after roster hydration completes so slow cold starts don't snap to a blank draft.
  useEffect(() => {
    if (mode === 'draft') {
      initializedRef.current = true;
      return;
    }
    if (selectedBotId !== null) {
      initializedRef.current = true;
      return;
    }
    if (bots.length > 0) {
      initializedRef.current = true;
      const preferred =
        (lastSelectedBotId && bots.find((b) => b.id === lastSelectedBotId)) || bots[0];
      if (preferred) {
        selectBot(preferred.id);
      }
      return;
    }
    if (!hydrated || (connection === 'connected' && !botsHydrated)) {
      return;
    }
    if (!initializedRef.current) {
      initializedRef.current = true;
      startDraft(null);
    }
  }, [
    bots,
    botsHydrated,
    connection,
    hydrated,
    lastSelectedBotId,
    mode,
    selectBot,
    selectedBotId,
    startDraft,
  ]);

  // Keep surgical per-Bot Signal Bus subscription synced with the selected Bot ID.
  useEffect(() => {
    if (mode !== 'bot' || !selectedBotId) {
      void openBot(null).catch(() => {});
      return;
    }
    if (connection !== 'connected' || !session) return;
    let cancelled = false;
    void openBot(selectedBotId).catch((err) => {
      if (!cancelled) {
        toast.error(formatBridgeError(err));
      }
    });
    return () => {
      cancelled = true;
    };
  }, [connection, mode, openBot, selectedBotId, session]);

  const activeThread =
    mode === 'bot' && botThread && botThread.detail.id === selectedBotId ? botThread : null;

  const answerBot = activeThread?.detail.id;
  const canReply = activeThread?.detail.status !== 'closed';
  const destination = useMemo(
    () => (answerBot ? { thread: `bot/${answerBot}`, editor: canReply ? editor : null } : null),
    [answerBot, canReply],
  );

  const draftProjectMeta = draftProject
    ? projects.find(
        (p) => p.node === draftProject.node && p.workspaceId === draftProject.workspaceId,
      )
    : null;

  return (
    <div className="flex h-full flex-col overflow-hidden">
      {mode === 'draft' ? (
        <div className="flex min-h-0 flex-1 flex-col items-center justify-center px-6 text-center select-none">
          <div className="flex h-11 w-11 items-center justify-center rounded-lg bg-wash text-accent">
            {draftProjectMeta ? (
              <FolderIcon className="h-5 w-5" />
            ) : (
              <BotsIcon className="h-5 w-5" />
            )}
          </div>
          <p className="mt-3 text-sm font-medium text-primary">
            {draftProjectMeta ? draftProjectMeta.name : '新分身'}
          </p>
          {draftProjectMeta ? (
            <>
              <p className="mt-1 max-w-md truncate font-mono text-2xs text-muted">
                {draftProjectMeta.root}
              </p>
              {draftProjectMeta.extraDirs.length > 0 ? (
                <p className="mt-0.5 text-2xs text-muted">
                  +{draftProjectMeta.extraDirs.length} 个附加目录
                </p>
              ) : null}
            </>
          ) : null}
        </div>
      ) : activeThread ? (
        <AnswerDestination value={destination}>
          <BotMessageStream thread={activeThread} />
        </AnswerDestination>
      ) : (
        <div className="flex min-h-0 flex-1 items-center justify-center text-xs text-muted select-none">
          加载中…
        </div>
      )}

      <BotComposer
        key={mode === 'draft' ? 'draft' : `bot:${selectedBotId}`}
        ref={editor}
        isDraft={mode === 'draft'}
        detail={mode === 'draft' ? null : (activeThread?.detail ?? null)}
        nodes={nodes}
        projects={projects}
      />

      <BotConfigSheet
        open={configSheetOpen}
        onOpenChange={setConfigSheetOpen}
        detail={activeThread?.detail ?? null}
        nodes={nodes}
        projects={projects}
        onArchived={(archivedId) => {
          const nextBot = bots.find((b) => b.id !== archivedId);
          if (nextBot) {
            selectBot(nextBot.id);
          } else {
            startDraft(null);
          }
        }}
      />

      <ProjectDialog
        open={projectDialogOpen}
        onOpenChange={(open) => {
          if (!open) closeProjectDialog();
        }}
        nodes={nodes}
        existingProjects={projects}
        editing={editingProject}
        remoteOnly={projectDialogRemoteOnly}
        onSaved={(saved) => {
          void refreshProjects();
          if (mode === 'draft') {
            setDraftProject({ node: saved.node, workspaceId: saved.workspaceId });
          }
        }}
        onRemoved={(removed) => {
          void refreshProjects();
          if (
            draftProject?.node === removed.node &&
            draftProject?.workspaceId === removed.workspaceId
          ) {
            setDraftProject(null);
          }
        }}
      />
    </div>
  );
}
