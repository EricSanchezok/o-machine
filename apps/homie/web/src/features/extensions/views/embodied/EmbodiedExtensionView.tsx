import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { useHomieStore } from '@/bridge/store';
import { EmbodiedIcon, ModelsIcon, PlusIcon, PulseIcon, StopIcon } from '@/design/icons';
import { Button, EmptyState, SegmentedTabs, Select, type SelectOption } from '@/design/primitives';
import { ExtensionPageShell } from '@/features/extensions/components/ExtensionPageShell';
import { callExtensionJson, useExtensionSignalRefresh } from '@/features/extensions/rpc';
import type { ExtensionViewProps } from '@/features/extensions/views/ExtensionViewHost';
import { EmbodiedBodiesTab } from '@/features/extensions/views/embodied/EmbodiedBodiesTab';
import { EmbodiedBodyDialog } from '@/features/extensions/views/embodied/EmbodiedBodyDialog';
import {
  type BodySheetTab,
  EmbodiedBodySheet,
} from '@/features/extensions/views/embodied/EmbodiedBodySheet';
import { EmbodiedCerebellumDialog } from '@/features/extensions/views/embodied/EmbodiedCerebellumDialog';
import { EmbodiedCerebellumsTab } from '@/features/extensions/views/embodied/EmbodiedCerebellumsTab';
import { EmbodiedTraceTab } from '@/features/extensions/views/embodied/EmbodiedTraceTab';
import {
  type ActionMode,
  type BodyListResponse,
  type BodySummary,
  type CerebellumCatalogProtocol,
  type CerebellumCatalogResponse,
  type CerebellumListResponse,
  type CerebellumSummary,
  type EmbodiedStatusReport,
  isBodyActive,
  isBodyAttentionNeeded,
  type SessionEmergencyStopResponse,
} from '@/features/extensions/views/embodied/types';

type EmbodiedTabId = 'bodies' | 'cerebellums' | 'trace';

/**
 * First-party L1 view for O-Machine's `embodied@1.0` contract.
 * Keeps the viewport calm across three focused tabs (`身体` · `小脑` · `决策流`) with zero
 * duplicate controls, live Signal-driven updates, and on-demand visual sensory capture.
 */
export default function EmbodiedExtensionView({ extension, services }: ExtensionViewProps) {
  const allExtensions = useHomieStore((s) => s.extensions.extensions);
  const latestSignal = useHomieStore((s) => {
    const list = s.extensions.recentSignals;
    return list.length > 0 ? list[list.length - 1] : null;
  });

  const [selectedNamespace, setSelectedNamespace] = useState<string>(services[0]?.namespace ?? '');
  const activeNamespace = useMemo(() => {
    if (services.some((s) => s.namespace === selectedNamespace)) return selectedNamespace;
    return services[0]?.namespace ?? null;
  }, [selectedNamespace, services]);

  const activeExtension = useMemo(() => {
    if (!activeNamespace) return extension;
    return (
      allExtensions.find((ext) => ext.controlNamespaces.includes(activeNamespace)) ?? extension
    );
  }, [activeNamespace, allExtensions, extension]);

  const [tab, setTab] = useState<EmbodiedTabId>('bodies');
  const [status, setStatus] = useState<EmbodiedStatusReport | null>(null);
  const [bodies, setBodies] = useState<BodySummary[]>([]);
  const [cerebellums, setCerebellums] = useState<CerebellumSummary[]>([]);
  const [modeDefaults, setModeDefaults] = useState<Partial<Record<ActionMode, string>>>({});
  const [catalog, setCatalog] = useState<CerebellumCatalogProtocol[]>([]);
  const [loading, setLoading] = useState(true);
  const [refreshing, setRefreshing] = useState(false);
  const [refreshTick, setRefreshTick] = useState(0);
  const [emergencyAllBusy, setEmergencyAllBusy] = useState(false);

  // Selected target for top-level Trace tab
  const [traceBodyId, setTraceBodyId] = useState<string | null>(null);

  // Overlays
  const [inspectBodyId, setInspectBodyId] = useState<string | null>(null);
  const [inspectTab, setInspectTab] = useState<BodySheetTab>('live');
  const [autoSenseRequest, setAutoSenseRequest] = useState<{
    bodyId: string;
    nonce: number;
  } | null>(null);
  const [bodyDialogOpen, setBodyDialogOpen] = useState(false);
  const [cerebellumDialogOpen, setCerebellumDialogOpen] = useState(false);
  const [editingCerebellum, setEditingCerebellum] = useState<CerebellumSummary | null>(null);

  const reqIdRef = useRef(0);
  const autoSenseSeqRef = useRef(0);
  const catalogLoadedNsRef = useRef<string | null>(null);
  const lastEmergencySigRef = useRef<string | null>(latestSignal?.id ?? null);

  const loadSnapshot = useCallback(
    async (silent = false) => {
      const reqId = ++reqIdRef.current;
      if (!activeNamespace) {
        setStatus(null);
        setBodies([]);
        setCerebellums([]);
        setModeDefaults({});
        setLoading(false);
        setRefreshing(false);
        return;
      }

      if (!silent) setRefreshing(true);
      try {
        const needCatalog = catalogLoadedNsRef.current !== activeNamespace;
        const [statusRes, bodiesRes, cerebellumsRes, catalogRes] = await Promise.all([
          callExtensionJson<EmbodiedStatusReport>(activeNamespace, 'status'),
          callExtensionJson<BodyListResponse>(activeNamespace, 'body.list', {}),
          callExtensionJson<CerebellumListResponse>(activeNamespace, 'cerebellum.list', {}),
          needCatalog
            ? callExtensionJson<CerebellumCatalogResponse>(activeNamespace, 'cerebellum.catalog')
            : Promise.resolve(null),
        ]);
        if (reqId !== reqIdRef.current) return;
        setStatus(statusRes);
        setBodies(bodiesRes.bodies);
        setCerebellums(cerebellumsRes.cerebellums);
        setModeDefaults(cerebellumsRes.mode_defaults ?? statusRes.mode_defaults ?? {});
        if (catalogRes) {
          catalogLoadedNsRef.current = activeNamespace;
          setCatalog(catalogRes.protocols);
        }
      } catch (err) {
        if (reqId === reqIdRef.current && !silent) {
          toast.error(formatBridgeError(err));
        }
      } finally {
        if (reqId === reqIdRef.current) {
          setLoading(false);
          setRefreshing(false);
        }
      }
    },
    [activeNamespace],
  );

  useEffect(() => {
    setLoading(true);
    void loadSnapshot(false);
    return () => {
      reqIdRef.current += 1;
    };
  }, [loadSnapshot]);

  const triggerSilentRefresh = useCallback(() => {
    void loadSnapshot(true);
    setRefreshTick((t) => t + 1);
  }, [loadSnapshot]);

  const triggerManualRefresh = useCallback(() => {
    void loadSnapshot(false);
    setRefreshTick((t) => t + 1);
  }, [loadSnapshot]);

  useExtensionSignalRefresh(activeNamespace ? `${activeNamespace}.` : '', triggerSilentRefresh);

  // Surface live emergency signal toast immediately while viewing the Embodied panel
  useEffect(() => {
    if (!activeNamespace || !latestSignal || latestSignal.id === lastEmergencySigRef.current) {
      return;
    }
    lastEmergencySigRef.current = latestSignal.id;
    if (latestSignal.name !== `${activeNamespace}.session.emergency`) return;
    try {
      const parsed = JSON.parse(latestSignal.payloadJson) as {
        body_id?: string;
        reason?: string;
      };
      const label = parsed.body_id ?? '具身身体';
      toast.warning(parsed.reason ? `${label} 触发急停：${parsed.reason}` : `${label} 触发急停`);
    } catch {
      toast.warning('具身会话触发急停');
    }
  }, [activeNamespace, latestSignal]);

  const activeBodiesCount = useMemo(() => bodies.filter(isBodyActive).length, [bodies]);
  const hasBodyAttention = useMemo(() => bodies.some(isBodyAttentionNeeded), [bodies]);
  const hasCircuitOpen = useMemo(() => cerebellums.some((c) => c.circuit_open), [cerebellums]);

  const instanceOptions = useMemo<SelectOption[]>(
    () =>
      services.map((svc) => ({
        value: svc.namespace,
        label: svc.namespace,
      })),
    [services],
  );

  async function handleEmergencyStopAll() {
    if (!activeNamespace || emergencyAllBusy) return;
    setEmergencyAllBusy(true);
    try {
      const res = await callExtensionJson<SessionEmergencyStopResponse>(
        activeNamespace,
        'session.emergency_stop',
        { reason: 'Homie 操作员全部急停' },
      );
      toast.warning(
        res.stopped_bodies.length > 0
          ? `已全部急停（${res.stopped_bodies.length} 个身体）`
          : '当前无运行中的身体',
      );
      triggerSilentRefresh();
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setEmergencyAllBusy(false);
    }
  }

  function handleInspectBody(bodyId: string, initialTab: BodySheetTab, autoSense = false) {
    setInspectBodyId(bodyId);
    setInspectTab(initialTab);
    setAutoSenseRequest(autoSense ? { bodyId, nonce: ++autoSenseSeqRef.current } : null);
  }

  const handleConsumeAutoSense = useCallback(() => {
    setAutoSenseRequest(null);
  }, []);

  function handleOpenTraceForBody(bodyId: string) {
    setTraceBodyId(bodyId);
    setTab('trace');
  }

  if (!activeNamespace) {
    return (
      <ExtensionPageShell extension={activeExtension}>
        <div className="homie-row-luminous rounded-lg">
          <EmptyState
            icon={<EmbodiedIcon className="h-7 w-7" />}
            label="具身扩展暂未上线，请在扩展中心检查状态"
            className="py-16"
          />
        </div>
      </ExtensionPageShell>
    );
  }

  return (
    <ExtensionPageShell
      extension={activeExtension}
      toolbarLeft={
        <div className="flex flex-wrap items-center gap-2">
          <SegmentedTabs
            value={tab}
            onValueChange={setTab}
            options={[
              {
                value: 'bodies',
                label: '身体',
                icon: <EmbodiedIcon className="h-3.5 w-3.5" />,
                badge: hasBodyAttention ? (
                  <span className="h-1.5 w-1.5 rounded-pill bg-err" />
                ) : undefined,
              },
              {
                value: 'cerebellums',
                label: '小脑',
                icon: <ModelsIcon className="h-3.5 w-3.5" />,
                badge: hasCircuitOpen ? (
                  <span className="h-1.5 w-1.5 rounded-pill bg-err" />
                ) : undefined,
              },
              {
                value: 'trace',
                label: '决策流',
                icon: <PulseIcon className="h-3.5 w-3.5" />,
              },
            ]}
          />
          {services.length > 1 ? (
            <Select
              value={activeNamespace}
              onValueChange={setSelectedNamespace}
              options={instanceOptions}
              label="切换具身实例"
              className="w-[144px]"
            />
          ) : null}
        </div>
      }
      toolbarActions={
        tab === 'bodies' ? (
          <>
            {/* Zero-redundancy rule: only show "全部急停" when >=2 bodies are active simultaneously */}
            {activeBodiesCount >= 2 ? (
              <Button
                size="sm"
                variant="danger"
                disabled={emergencyAllBusy}
                onClick={() => void handleEmergencyStopAll()}
              >
                <StopIcon className="h-3.5 w-3.5" />
                <span>全部急停</span>
              </Button>
            ) : null}
            <Button size="sm" variant="primary" onClick={() => setBodyDialogOpen(true)}>
              <PlusIcon className="h-3.5 w-3.5" />
              <span>添加身体</span>
            </Button>
          </>
        ) : tab === 'cerebellums' ? (
          <Button
            size="sm"
            variant="primary"
            onClick={() => {
              setEditingCerebellum(null);
              setCerebellumDialogOpen(true);
            }}
          >
            <PlusIcon className="h-3.5 w-3.5" />
            <span>添加小脑</span>
          </Button>
        ) : null
      }
      onRefresh={triggerManualRefresh}
      refreshing={refreshing}
      onConfigSaved={triggerSilentRefresh}
    >
      {tab === 'bodies' ? (
        <EmbodiedBodiesTab
          namespace={activeNamespace}
          status={status}
          bodies={bodies}
          cerebellums={cerebellums}
          loading={loading}
          onAddBody={() => setBodyDialogOpen(true)}
          onInspectBody={handleInspectBody}
          onOpenTraceForBody={handleOpenTraceForBody}
          onMutated={triggerSilentRefresh}
        />
      ) : tab === 'cerebellums' ? (
        <EmbodiedCerebellumsTab
          namespace={activeNamespace}
          cerebellums={cerebellums}
          modeDefaults={modeDefaults}
          catalog={catalog}
          bodies={bodies}
          loading={loading}
          onAddCerebellum={() => {
            setEditingCerebellum(null);
            setCerebellumDialogOpen(true);
          }}
          onEditCerebellum={(item) => {
            setEditingCerebellum(item);
            setCerebellumDialogOpen(true);
          }}
          onMutated={triggerSilentRefresh}
        />
      ) : (
        <EmbodiedTraceTab
          namespace={activeNamespace}
          bodies={bodies}
          cerebellums={cerebellums}
          selectedBodyId={traceBodyId}
          onSelectBodyId={setTraceBodyId}
          refreshTick={refreshTick}
          onGoAddBody={() => {
            setTab('bodies');
            setBodyDialogOpen(true);
          }}
        />
      )}

      <EmbodiedBodySheet
        namespace={activeNamespace}
        status={status}
        bodyId={inspectBodyId}
        initialTab={inspectTab}
        autoSenseRequest={autoSenseRequest}
        onConsumeAutoSense={handleConsumeAutoSense}
        cerebellums={cerebellums}
        refreshTick={refreshTick}
        onClose={() => {
          setInspectBodyId(null);
          setAutoSenseRequest(null);
        }}
        onOpenTraceForBody={handleOpenTraceForBody}
        onMutated={triggerSilentRefresh}
      />

      <EmbodiedBodyDialog
        open={bodyDialogOpen}
        onOpenChange={setBodyDialogOpen}
        namespace={activeNamespace}
        status={status}
        cerebellums={cerebellums}
        onCreated={triggerSilentRefresh}
      />

      <EmbodiedCerebellumDialog
        open={cerebellumDialogOpen}
        onOpenChange={(open) => {
          setCerebellumDialogOpen(open);
          if (!open) setEditingCerebellum(null);
        }}
        namespace={activeNamespace}
        catalog={catalog}
        existing={cerebellums}
        editing={editingCerebellum}
        onSaved={triggerSilentRefresh}
      />
    </ExtensionPageShell>
  );
}
