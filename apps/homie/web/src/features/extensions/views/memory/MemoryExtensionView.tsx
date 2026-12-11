import { useCallback, useEffect, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import {
  AclShieldIcon,
  DreamIcon,
  ExportIcon,
  GraphNetworkIcon,
  MemoryIcon,
  PlusIcon,
  ProfileDocIcon,
  RefreshIcon,
} from '@/design/icons';
import {
  Button,
  EmptyState,
  IconButton,
  MenuItem,
  SegmentedTabs,
  Select,
  Switch,
} from '@/design/primitives';
import { ExtensionExportDialog } from '@/features/extensions/components/ExtensionExportDialog';
import { ExtensionPageShell } from '@/features/extensions/components/ExtensionPageShell';
import { callExtensionJson, useExtensionSignalRefresh } from '@/features/extensions/rpc';
import type { ExtensionViewProps } from '@/features/extensions/views/ExtensionViewHost';
import { MemoryAclDialog } from '@/features/extensions/views/memory/MemoryAclDialog';
import { MemoryBrowseTab } from '@/features/extensions/views/memory/MemoryBrowseTab';
import { MemoryGraphTab } from '@/features/extensions/views/memory/MemoryGraphTab';
import { MemoryInspectSheet } from '@/features/extensions/views/memory/MemoryInspectSheet';
import { MemoryModelsTab } from '@/features/extensions/views/memory/MemoryModelsTab';
import { RememberMemoryDialog } from '@/features/extensions/views/memory/RememberMemoryDialog';
import type {
  BankSummary,
  MemoryBankListResponse,
  MemoryDreamReport,
  MemoryExportResponse,
  MemoryStatusReport,
} from '@/features/extensions/views/memory/types';

type MemoryTabId = 'browse' | 'models' | 'graph';

/**
 * First-party L1 view for O-Machine's `memory@1.0` contract.
 * Keeps primary focus on 3 clean tabs (`记忆` · `画像` · `图谱`) + slide-over `MemoryInspectSheet`,
 * while tucking low-frequency actions (`+ 记住`, `整理`, `配置`, `分身权限`, `导出 Markdown`) into
 * the unified `ExtensionPageShell` toolbar and modals.
 */
export default function MemoryExtensionView({ extension, services }: ExtensionViewProps) {
  const primaryNamespace = services[0]?.namespace ?? null;

  const [tab, setTab] = useState<MemoryTabId>('browse');
  const [status, setStatus] = useState<MemoryStatusReport | null>(null);
  const [banks, setBanks] = useState<BankSummary[]>([]);
  const [refreshTick, setRefreshTick] = useState(0);
  const [refreshing, setRefreshing] = useState(false);
  const [dreaming, setDreaming] = useState(false);

  // Cross-tab shared filters & inspect sheet
  const [selectedBank, setSelectedBank] = useState('__all__');
  const [searchQuery, setSearchQuery] = useState('');
  const [inspectId, setInspectId] = useState<string | null>(null);

  // Secondary modal states
  const [rememberOpen, setRememberOpen] = useState(false);
  const [aclOpen, setAclOpen] = useState(false);
  const [exportOpen, setExportOpen] = useState(false);
  const [exportBank, setExportBank] = useState('__all__');
  const [exportIncludeModels, setExportIncludeModels] = useState(true);
  const [exportIncludeHistorical, setExportIncludeHistorical] = useState(false);

  const reqIdRef = useRef(0);

  const loadSummary = useCallback(async () => {
    const reqId = ++reqIdRef.current;
    if (!primaryNamespace) {
      setStatus(null);
      setBanks([]);
      setRefreshing(false);
      return;
    }
    setRefreshing(true);
    try {
      const [statusRes, bankRes] = await Promise.all([
        callExtensionJson<MemoryStatusReport>(primaryNamespace, 'status'),
        callExtensionJson<MemoryBankListResponse>(primaryNamespace, 'bank.list'),
      ]);
      if (reqId !== reqIdRef.current) return;
      setStatus(statusRes);
      setBanks(bankRes.banks);
    } catch (err) {
      if (reqId === reqIdRef.current) {
        toast.error(formatBridgeError(err));
      }
    } finally {
      if (reqId === reqIdRef.current) {
        setRefreshing(false);
      }
    }
  }, [primaryNamespace]);

  useEffect(() => {
    void loadSummary();
    return () => {
      reqIdRef.current += 1;
    };
  }, [loadSummary]);

  const triggerFullRefresh = useCallback(() => {
    void loadSummary();
    setRefreshTick((t) => t + 1);
  }, [loadSummary]);

  useExtensionSignalRefresh('memory.', triggerFullRefresh);

  async function handleDream(forceCompile = false) {
    if (!primaryNamespace || dreaming) return;
    setDreaming(true);
    try {
      const report = await callExtensionJson<MemoryDreamReport>(primaryNamespace, 'dream', {
        ingest: false,
        force_compile: forceCompile,
      });
      const parts: string[] = [];
      if (report.memories_superseded > 0) parts.push(`更新 ${report.memories_superseded} 条`);
      if (report.entities_consolidated > 0) parts.push(`归并 ${report.entities_consolidated} 实体`);
      if (report.observations_created > 0) parts.push(`提炼 ${report.observations_created} 洞察`);
      if (report.models_recompiled > 0) parts.push(`刷新 ${report.models_recompiled} 份画像`);
      toast.success(
        parts.length > 0 ? `整理完成：${parts.join(' · ')}` : '整理完成，记忆已处于最新状态',
      );
      triggerFullRefresh();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setDreaming(false);
    }
  }

  function handleSearchEntity(entityName: string) {
    setSearchQuery(entityName);
    setTab('browse');
  }

  if (!primaryNamespace) {
    return (
      <ExtensionPageShell extension={extension}>
        <div className="homie-row-luminous rounded-lg">
          <EmptyState
            icon={<MemoryIcon className="h-7 w-7" />}
            label="记忆扩展暂未上线，请在扩展中心检查状态"
            className="py-16"
          />
        </div>
      </ExtensionPageShell>
    );
  }

  return (
    <ExtensionPageShell
      extension={extension}
      toolbarLeft={
        <SegmentedTabs
          value={tab}
          onValueChange={setTab}
          options={[
            { value: 'browse', label: '记忆', icon: <MemoryIcon className="h-3.5 w-3.5" /> },
            {
              value: 'models',
              label: '画像',
              icon: <ProfileDocIcon className="h-3.5 w-3.5" />,
              badge:
                status && status.mental_models_dirty > 0 ? (
                  <span className="h-1.5 w-1.5 rounded-pill bg-warn" />
                ) : undefined,
            },
            { value: 'graph', label: '图谱', icon: <GraphNetworkIcon className="h-3.5 w-3.5" /> },
          ]}
        />
      }
      toolbarActions={
        <>
          <Button size="sm" variant="primary" onClick={() => setRememberOpen(true)}>
            <PlusIcon className="h-3.5 w-3.5" />
            <span>记住</span>
          </Button>
          <IconButton
            label={dreaming ? '正在整理记忆…' : '整理记忆'}
            tooltipSide="bottom"
            disabled={dreaming}
            onClick={() => void handleDream(false)}
          >
            <DreamIcon
              className={dreaming ? 'h-3.5 w-3.5 animate-pulse text-accent' : 'h-3.5 w-3.5'}
            />
          </IconButton>
        </>
      }
      onConfigSaved={triggerFullRefresh}
      overflowMenu={(close) => (
        <>
          <MenuItem
            icon={<AclShieldIcon className="h-3.5 w-3.5" />}
            onClick={() => {
              close();
              setAclOpen(true);
            }}
          >
            分身权限
          </MenuItem>
          <MenuItem
            icon={<ExportIcon className="h-3.5 w-3.5" />}
            onClick={() => {
              close();
              setExportOpen(true);
            }}
          >
            导出 Markdown
          </MenuItem>
          <MenuItem
            icon={<RefreshIcon className="h-3.5 w-3.5" />}
            disabled={refreshing}
            onClick={() => {
              close();
              triggerFullRefresh();
            }}
          >
            刷新数据
          </MenuItem>
        </>
      )}
    >
      {tab === 'browse' ? (
        <MemoryBrowseTab
          namespace={primaryNamespace}
          status={status}
          banks={banks}
          refreshTick={refreshTick}
          selectedBank={selectedBank}
          onSelectBank={setSelectedBank}
          searchQuery={searchQuery}
          onSearchQueryChange={setSearchQuery}
          onInspectMemory={setInspectId}
          onMutated={triggerFullRefresh}
        />
      ) : tab === 'models' ? (
        <MemoryModelsTab
          namespace={primaryNamespace}
          refreshTick={refreshTick}
          dreaming={dreaming}
          onTriggerDream={(force) => void handleDream(Boolean(force))}
          onInspectMemory={setInspectId}
        />
      ) : (
        <MemoryGraphTab
          namespace={primaryNamespace}
          banks={banks}
          refreshTick={refreshTick}
          selectedBank={selectedBank}
          onSelectBank={setSelectedBank}
          onInspectMemory={setInspectId}
          onSearchEntity={handleSearchEntity}
        />
      )}

      <MemoryInspectSheet
        namespace={primaryNamespace}
        memoryId={inspectId}
        onClose={() => setInspectId(null)}
        onSelectMemory={setInspectId}
        onSearchEntity={handleSearchEntity}
        onForgotten={triggerFullRefresh}
      />

      <RememberMemoryDialog
        open={rememberOpen}
        onOpenChange={setRememberOpen}
        namespace={primaryNamespace}
        banks={banks}
        defaultBank={selectedBank}
        onSaved={triggerFullRefresh}
      />

      <MemoryAclDialog open={aclOpen} onOpenChange={setAclOpen} namespace={primaryNamespace} />

      <ExtensionExportDialog
        open={exportOpen}
        onOpenChange={setExportOpen}
        title="导出记忆 Markdown"
        reloadKey={`${primaryNamespace}:${exportBank}:${exportIncludeModels}:${exportIncludeHistorical}`}
        copyLabel="复制全文"
        copySuccessMessage="已复制 Markdown"
        wrapText
        load={async () => {
          const res = await callExtensionJson<MemoryExportResponse>(primaryNamespace, 'export', {
            bank: exportBank === '__all__' ? undefined : exportBank,
            include_models: exportIncludeModels,
            include_historical: exportIncludeHistorical,
          });
          return {
            content: res.markdown,
            description: `${res.models_count} 份画像 · ${res.active_count} 条活跃 · ${res.historical_count} 条历史`,
          };
        }}
        controls={
          <div className="flex flex-wrap items-center justify-between gap-3">
            <div className="w-44">
              <Select
                value={exportBank}
                onValueChange={setExportBank}
                label="导出记忆库"
                options={[
                  { value: '__all__', label: '全部记忆库' },
                  ...banks.map((b) => ({ value: b.bank, label: b.bank })),
                ]}
              />
            </div>
            <div className="flex items-center gap-4 text-xs text-secondary">
              <div className="flex items-center gap-2">
                <span>含画像</span>
                <Switch
                  label="包含心智画像"
                  checked={exportIncludeModels}
                  onCheckedChange={setExportIncludeModels}
                />
              </div>
              <div className="flex items-center gap-2">
                <span>含历史</span>
                <Switch
                  label="包含历史记录"
                  checked={exportIncludeHistorical}
                  onCheckedChange={setExportIncludeHistorical}
                />
              </div>
            </div>
          </div>
        }
      />
    </ExtensionPageShell>
  );
}
