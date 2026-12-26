import { AnimatePresence, motion } from 'motion/react';
import { useEffect, useMemo, useRef, useState } from 'react';
import { homieBridge } from '@/bridge/client';
import type { BotProjectRef, BotSummary } from '@/bridge/generated';
import { selectActiveMachineName, selectBots, useHomieStore } from '@/bridge/store';
import { cn } from '@/design/cn';
import {
  ArchiveIcon,
  ArrowLeftIcon,
  CaretDownIcon,
  CaretRightIcon,
  CloseIcon,
  EditIcon,
  FolderIcon,
  PlusIcon,
  SearchIcon,
} from '@/design/icons';
import { SPRING_FLUID, SPRING_SNAPPY } from '@/design/motion';
import { IconButton, StatusDot } from '@/design/primitives';
import { groupBotsByProject, useBotWorkspaceStore } from '@/features/bots/botWorkspaceStore';
import { AddProjectTrigger } from '@/features/workspace/AddProjectTrigger';
import {
  useWorkspaceProjects,
  type WorkspaceProject,
  workspaceProjectKey,
} from '@/features/workspace/projects';

function botStatusTone(status: BotSummary['status']): 'ok' | 'err' | 'idle' {
  if (status === 'running') return 'ok';
  if (status === 'failed') return 'err';
  return 'idle';
}

function BotListRow({
  bot,
  active,
  indented = false,
  subtitle,
  badgeText,
  onSelect,
}: {
  bot: BotSummary;
  active: boolean;
  indented?: boolean;
  subtitle?: string | null;
  badgeText?: string | null;
  onSelect: () => void;
}) {
  const running = bot.status === 'running';
  return (
    <button
      type="button"
      onClick={onSelect}
      className={cn(
        'group relative flex w-full cursor-pointer items-center justify-between gap-2 rounded-sm py-1.5 pr-2 text-left text-xs transition-colors outline-none',
        indented ? 'pl-5' : 'pl-2.5',
        active ? 'font-medium text-primary' : 'text-secondary hover:bg-wash hover:text-primary',
      )}
    >
      {active ? (
        <motion.span
          layoutId="homie-bot-sidebar-active"
          transition={SPRING_SNAPPY}
          className="homie-row-luminous pointer-events-none absolute inset-0 rounded-sm"
        />
      ) : null}
      <span className="relative z-10 flex min-w-0 flex-1 items-center gap-2">
        <StatusDot tone={botStatusTone(bot.status)} pulse={running} />
        <span className="min-w-0 flex-1">
          <span className="block truncate">{bot.name}</span>
          {subtitle ? (
            <span className="block truncate text-2xs font-normal text-muted">{subtitle}</span>
          ) : null}
        </span>
      </span>
      {badgeText ? (
        <span className="relative z-10 shrink-0 text-2xs text-muted">{badgeText}</span>
      ) : null}
    </button>
  );
}

/**
 * Plan A single drill-in sidebar rendered inside the existing `212px` `PanelSidebar` whenever
 * `activeTab === 'bots'`. Displays strictly persisted Bots — ephemeral un-sent drafts never
 * insert phantom entries into the sidebar.
 */
export function BotSidebar() {
  const exitBotsWorkspace = useHomieStore((s) => s.exitBotsWorkspace);
  const activeBots = useHomieStore(selectBots);
  const activeMachineName = useHomieStore(selectActiveMachineName);

  const mode = useBotWorkspaceStore((s) => s.mode);
  const selectedBotId = useBotWorkspaceStore((s) => s.selectedBotId);
  const draftProject = useBotWorkspaceStore((s) => s.draftProject);
  const sidebarView = useBotWorkspaceStore((s) => s.sidebarView);
  const searchQuery = useBotWorkspaceStore((s) => s.searchQuery);
  const selectBot = useBotWorkspaceStore((s) => s.selectBot);
  const startDraft = useBotWorkspaceStore((s) => s.startDraft);
  const openArchivedView = useBotWorkspaceStore((s) => s.openArchivedView);
  const closeArchivedView = useBotWorkspaceStore((s) => s.closeArchivedView);
  const setSearchQuery = useBotWorkspaceStore((s) => s.setSearchQuery);
  const openProjectDialog = useBotWorkspaceStore((s) => s.openProjectDialog);

  const { nodes, projects, refresh: refreshProjects } = useWorkspaceProjects();
  const [collapsedKeys, setCollapsedKeys] = useState<Set<string>>(() => new Set());
  const [queryItems, setQueryItems] = useState<BotSummary[]>([]);
  const [queryLoading, setQueryLoading] = useState(false);
  const queryReqRef = useRef(0);

  const isArchivedView = sidebarView === 'archived';
  const trimmedQuery = searchQuery.trim();
  const useRemoteQuery = isArchivedView || trimmedQuery.length > 0;

  // biome-ignore lint/correctness/useExhaustiveDependencies: re-query remote archived/search list when host or active roster count changes
  useEffect(() => {
    if (!useRemoteQuery) {
      setQueryItems([]);
      setQueryLoading(false);
      return;
    }
    const reqId = ++queryReqRef.current;
    setQueryLoading(true);
    const timer = window.setTimeout(() => {
      void homieBridge
        .queryBots({
          archived: isArchivedView,
          keyword: trimmedQuery.length > 0 ? trimmedQuery : null,
          limit: 80,
        })
        .then((page) => {
          if (reqId !== queryReqRef.current) return;
          setQueryItems(page.items);
        })
        .catch(() => {
          if (reqId !== queryReqRef.current) return;
          setQueryItems([]);
        })
        .finally(() => {
          if (reqId === queryReqRef.current) setQueryLoading(false);
        });
    }, 160);

    return () => {
      window.clearTimeout(timer);
    };
  }, [activeMachineName, isArchivedView, trimmedQuery, useRemoteQuery, activeBots.length]);

  const { projectGroups, generalBots } = useMemo(
    () => groupBotsByProject(activeBots, projects),
    [activeBots, projects],
  );

  function toggleProjectCollapsed(key: string) {
    setCollapsedKeys((prev) => {
      const next = new Set(prev);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  }

  function expandProject(key: string) {
    setCollapsedKeys((prev) => {
      if (!prev.has(key)) return prev;
      const next = new Set(prev);
      next.delete(key);
      return next;
    });
  }

  function handleGlobalNewBot() {
    closeArchivedView();
    startDraft(null);
  }

  const showNodeLabel = nodes.length > 1;

  function renderProjectSection(project: WorkspaceProject, bots: BotSummary[]) {
    const key = workspaceProjectKey(project.node, project.workspaceId);
    const collapsed = collapsedKeys.has(key);
    const projectRef: BotProjectRef = { node: project.node, workspaceId: project.workspaceId };

    return (
      <div key={key} className="space-y-0.5">
        <div className="group flex items-center justify-between gap-1 rounded-sm px-1.5 py-1 hover:bg-wash/70">
          <button
            type="button"
            onClick={() => toggleProjectCollapsed(key)}
            className="flex min-w-0 flex-1 cursor-pointer items-center gap-1.5 text-left outline-none"
          >
            {collapsed ? (
              <CaretRightIcon className="h-3 w-3 shrink-0 text-muted" />
            ) : (
              <CaretDownIcon className="h-3 w-3 shrink-0 text-muted" />
            )}
            <FolderIcon className="h-3.5 w-3.5 shrink-0 text-muted" />
            <span className="truncate text-xs font-medium text-secondary group-hover:text-primary">
              {project.name}
            </span>
            {showNodeLabel ? (
              <span className="shrink-0 text-2xs text-muted">{project.nodeLabel}</span>
            ) : null}
          </button>

          <div className="flex shrink-0 items-center gap-0.5 opacity-0 transition-opacity group-hover:opacity-100">
            <button
              type="button"
              aria-label={`在 ${project.name} 新建分身`}
              title="在此项目新建分身"
              onClick={() => {
                closeArchivedView();
                expandProject(key);
                startDraft(projectRef);
              }}
              className="flex h-5 w-5 cursor-pointer items-center justify-center rounded-sm text-muted transition-colors outline-none hover:bg-wash-hover hover:text-primary"
            >
              <PlusIcon className="h-3 w-3" />
            </button>
            <button
              type="button"
              aria-label={`编辑项目 ${project.name}`}
              title="编辑项目"
              onClick={() => openProjectDialog(project)}
              className="flex h-5 w-5 cursor-pointer items-center justify-center rounded-sm text-muted transition-colors outline-none hover:bg-wash-hover hover:text-primary"
            >
              <EditIcon className="h-3 w-3" />
            </button>
          </div>
        </div>

        <AnimatePresence initial={false}>
          {!collapsed && bots.length > 0 ? (
            <motion.div
              key={`${key}-items`}
              initial={{ opacity: 0, height: 0 }}
              animate={{ opacity: 1, height: 'auto' }}
              exit={{ opacity: 0, height: 0 }}
              transition={SPRING_FLUID}
              className="space-y-0.5 overflow-hidden"
            >
              {bots.map((bot) => (
                <BotListRow
                  key={bot.id}
                  bot={bot}
                  indented
                  active={mode === 'bot' && selectedBotId === bot.id}
                  onSelect={() => selectBot(bot.id)}
                />
              ))}
            </motion.div>
          ) : null}
        </AnimatePresence>
      </div>
    );
  }

  return (
    <div className="flex min-h-0 flex-1 flex-col">
      {/* Drill-in back row + global project & unbound Bot creation */}
      <div className="flex shrink-0 items-center justify-between gap-1 px-2.5 pb-2">
        {isArchivedView ? (
          <button
            type="button"
            onClick={closeArchivedView}
            className="inline-flex cursor-pointer items-center gap-1.5 rounded-sm px-2 py-1 text-xs font-medium text-secondary transition-colors outline-none hover:bg-wash hover:text-primary"
          >
            <ArrowLeftIcon className="h-3.5 w-3.5" />
            <span>活跃分身</span>
          </button>
        ) : (
          <>
            <button
              type="button"
              onClick={exitBotsWorkspace}
              className="inline-flex cursor-pointer items-center gap-1.5 rounded-sm px-2 py-1 text-xs font-medium text-secondary transition-colors outline-none hover:bg-wash hover:text-primary"
            >
              <ArrowLeftIcon className="h-3.5 w-3.5" />
              <span>返回</span>
            </button>

            <div className="flex items-center gap-0.5">
              <AddProjectTrigger
                variant="icon"
                nodes={nodes}
                existingProjects={projects}
                onLocalPicked={(res) => {
                  expandProject(workspaceProjectKey(res.node, res.workspaceId));
                  void refreshProjects();
                }}
                onOpenRemoteDialog={() => openProjectDialog(null, { remoteOnly: true })}
              />
              <IconButton
                label="新建分身"
                tooltipSide="bottom"
                active={mode === 'draft' && draftProject === null}
                onClick={handleGlobalNewBot}
                className="h-7 w-7"
              >
                <PlusIcon className="h-3.5 w-3.5" />
              </IconButton>
            </div>
          </>
        )}
      </div>

      {/* Compact search */}
      <div className="shrink-0 px-2.5 pb-2.5">
        <div className="relative">
          <SearchIcon className="pointer-events-none absolute top-1/2 left-2.5 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
          <input
            type="text"
            value={searchQuery}
            onChange={(ev) => setSearchQuery(ev.target.value)}
            placeholder={isArchivedView ? '搜索已归档分身…' : '搜索分身…'}
            aria-label={isArchivedView ? '搜索已归档分身' : '搜索分身'}
            className="h-7.5 w-full rounded-sm bg-wash pr-7 pl-8 text-xs text-primary placeholder:text-muted outline-none transition-colors focus:bg-floating select-text"
          />
          {searchQuery ? (
            <button
              type="button"
              aria-label="清空搜索"
              onClick={() => setSearchQuery('')}
              className="absolute top-1/2 right-1.5 flex h-5 w-5 -translate-y-1/2 cursor-pointer items-center justify-center rounded-pill text-muted transition-colors outline-none hover:text-primary"
            >
              <CloseIcon className="h-3 w-3" />
            </button>
          ) : null}
        </div>
      </div>

      {/* Scrollable project tree or search/archive list */}
      <nav className="homie-scroll min-h-0 flex-1 space-y-2.5 overflow-y-auto px-2 pb-2">
        {useRemoteQuery ? (
          queryLoading ? (
            <p className="px-2.5 py-6 text-center text-2xs text-muted">加载中…</p>
          ) : queryItems.length === 0 ? (
            <div className="space-y-2 px-2.5 py-6 text-center">
              <p className="text-2xs text-muted">
                {isArchivedView ? '暂无已归档分身' : '无匹配分身'}
              </p>
              {!isArchivedView ? (
                <button
                  type="button"
                  onClick={() => openArchivedView(true)}
                  className="cursor-pointer text-2xs text-accent transition-opacity outline-none hover:opacity-80"
                >
                  在已归档中查找
                </button>
              ) : null}
            </div>
          ) : (
            <div className="space-y-0.5">
              {queryItems.map((bot) => (
                <BotListRow
                  key={bot.id}
                  bot={bot}
                  active={mode === 'bot' && selectedBotId === bot.id}
                  subtitle={bot.status === 'failed' ? '任务未能完成' : (bot.statusNote ?? bot.role)}
                  onSelect={() => selectBot(bot.id)}
                />
              ))}
            </div>
          )
        ) : (
          <>
            {projectGroups.map(({ project, bots }) => renderProjectSection(project, bots))}

            {generalBots.length > 0 ? (
              <div className="space-y-0.5">
                <div className="px-2 py-1">
                  <span className="text-2xs font-medium text-muted">通用</span>
                </div>
                {generalBots.map(({ bot, offlineProject }) => (
                  <BotListRow
                    key={bot.id}
                    bot={bot}
                    active={mode === 'bot' && selectedBotId === bot.id}
                    badgeText={offlineProject ? '离线' : null}
                    onSelect={() => selectBot(bot.id)}
                  />
                ))}
              </div>
            ) : projectGroups.length === 0 ? (
              <p className="px-2 py-6 text-center text-2xs text-muted">暂无活跃分身</p>
            ) : null}
          </>
        )}
      </nav>

      {/* Quiet footer entry for archived Bots */}
      {!isArchivedView ? (
        <div className="shrink-0 px-2 pb-1.5">
          <button
            type="button"
            onClick={() => openArchivedView(false)}
            className="flex w-full cursor-pointer items-center gap-2 rounded-sm px-2.5 py-1.5 text-left text-xs text-muted transition-colors outline-none hover:bg-wash hover:text-primary"
          >
            <ArchiveIcon className="h-3.5 w-3.5 shrink-0" />
            <span>已归档</span>
          </button>
        </div>
      ) : null}
    </div>
  );
}
