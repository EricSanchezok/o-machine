import {
  type PointerEvent as ReactPointerEvent,
  type WheelEvent as ReactWheelEvent,
  useCallback,
  useEffect,
  useMemo,
  useRef,
  useState,
} from 'react';
import { toast } from 'sonner';
import { formatBridgeError } from '@/bridge/client';
import { cn } from '@/design/cn';
import {
  EntityTagIcon,
  FocusResetIcon,
  GraphNetworkIcon,
  MinusIcon,
  PlusIcon,
  SearchIcon,
} from '@/design/icons';
import {
  Badge,
  EmptyState,
  IconButton,
  Input,
  SegmentedTabs,
  Select,
  Skeleton,
} from '@/design/primitives';
import { callExtensionJson } from '@/features/extensions/rpc';
import {
  buildGraphSimulation,
  type GraphSimulation,
  type SimNode,
  stepSimulation,
} from '@/features/extensions/views/memory/forceGraph';
import {
  ALL_EDGE_KINDS,
  type BankSummary,
  EDGE_KIND_META,
  type EdgeKind,
  type EntitySummary,
  MEMORY_KIND_META,
  type MemoryEntityListResponse,
  type MemoryGraphResponse,
} from '@/features/extensions/views/memory/types';

export interface MemoryGraphTabProps {
  namespace: string | null;
  banks: readonly BankSummary[];
  refreshTick: number;
  selectedBank: string;
  onSelectBank: (bank: string) => void;
  onInspectMemory: (memoryId: string) => void;
  onSearchEntity: (entityName: string) => void;
}

const CANVAS_W = 760;
const CANVAS_H = 440;

/**
 * L1.5 Associative Memory Graph (`memory.graph`) & Canonical Entity Directory
 * (`memory.entity.list`). Uses zero external graph packages and 100% skin-aware design tokens.
 */
export function MemoryGraphTab({
  namespace,
  banks,
  refreshTick,
  selectedBank,
  onSelectBank,
  onInspectMemory,
  onSearchEntity,
}: MemoryGraphTabProps) {
  const [subMode, setSubMode] = useState<'graph' | 'entities'>('graph');
  const [includeEntities, setIncludeEntities] = useState(true);
  const [activeEdgeKinds, setActiveEdgeKinds] = useState<Set<EdgeKind>>(
    () => new Set<EdgeKind>(ALL_EDGE_KINDS),
  );

  // Graph state
  const [snapshot, setSnapshot] = useState<MemoryGraphResponse | null>(null);
  const [graphLoading, setGraphLoading] = useState(false);
  const [hoveredId, setHoveredId] = useState<string | null>(null);
  const [pan, setPan] = useState({ x: 0, y: 0 });
  const [zoom, setZoom] = useState(1);
  const [, setSimVersion] = useState(0);

  const simRef = useRef<GraphSimulation | null>(null);
  const rafRef = useRef<number | null>(null);
  const dragRef = useRef<
    | { mode: 'pan'; startX: number; startY: number; origX: number; origY: number }
    | { mode: 'node'; nodeId: string; moved: boolean; startX: number; startY: number }
    | null
  >(null);
  const svgRef = useRef<SVGSVGElement | null>(null);

  // Entity directory state
  const [entities, setEntities] = useState<EntitySummary[]>([]);
  const [entityQuery, setEntityQuery] = useState('');
  const [entityLoading, setEntityLoading] = useState(false);

  const stopRelaxLoop = useCallback(() => {
    if (rafRef.current !== null) {
      window.cancelAnimationFrame(rafRef.current);
      rafRef.current = null;
    }
  }, []);

  const kickRelaxLoop = useCallback(() => {
    stopRelaxLoop();
    let ticks = 0;
    const step = () => {
      const sim = simRef.current;
      if (!sim) return;
      const energy = stepSimulation(sim, CANVAS_W, CANVAS_H, 0.28);
      setSimVersion((v) => v + 1);
      ticks += 1;
      if (energy > 0.35 && ticks < 80) {
        rafRef.current = window.requestAnimationFrame(step);
      } else {
        rafRef.current = null;
      }
    };
    rafRef.current = window.requestAnimationFrame(step);
  }, [stopRelaxLoop]);

  useEffect(() => () => stopRelaxLoop(), [stopRelaxLoop]);

  const loadGraph = useCallback(async () => {
    if (!namespace) {
      setSnapshot(null);
      return;
    }
    setGraphLoading(true);
    try {
      const res = await callExtensionJson<MemoryGraphResponse>(namespace, 'graph', {
        bank: selectedBank === '__all__' ? undefined : selectedBank,
        max_nodes: 120,
      });
      setSnapshot(res);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setGraphLoading(false);
    }
  }, [namespace, selectedBank]);

  const loadEntities = useCallback(async () => {
    if (!namespace) {
      setEntities([]);
      return;
    }
    setEntityLoading(true);
    try {
      const res = await callExtensionJson<MemoryEntityListResponse>(namespace, 'entity.list', {
        bank: selectedBank === '__all__' ? undefined : selectedBank,
        query: entityQuery.trim() || undefined,
        active_only: true,
        limit: 100,
      });
      setEntities(res.entities);
    } catch (err) {
      toast.error(formatBridgeError(err));
    } finally {
      setEntityLoading(false);
    }
  }, [entityQuery, namespace, selectedBank]);

  useEffect(() => {
    void refreshTick;
    if (subMode === 'graph') {
      void loadGraph();
    } else {
      void loadEntities();
    }
  }, [loadEntities, loadGraph, refreshTick, subMode]);

  // Rebuild settled simulation whenever snapshot or visual filters change.
  useEffect(() => {
    stopRelaxLoop();
    if (!snapshot || snapshot.nodes.length === 0) {
      simRef.current = null;
      setSimVersion((v) => v + 1);
      return;
    }
    simRef.current = buildGraphSimulation(snapshot, {
      activeEdgeKinds,
      includeEntities,
      width: CANVAS_W,
      height: CANVAS_H,
    });
    setPan({ x: 0, y: 0 });
    setZoom(1);
    setHoveredId(null);
    setSimVersion((v) => v + 1);
  }, [activeEdgeKinds, includeEntities, snapshot, stopRelaxLoop]);

  const sim = simRef.current;

  const neighborSet = useMemo(() => {
    if (!hoveredId || !sim) return null;
    const set = new Set<string>([hoveredId]);
    for (const link of sim.links) {
      if (link.source === hoveredId) set.add(link.target);
      else if (link.target === hoveredId) set.add(link.source);
    }
    return set;
  }, [hoveredId, sim]);

  const hoveredNode: SimNode | null =
    hoveredId && sim ? (sim.nodeMap.get(hoveredId) ?? null) : null;

  function clientToGraph(clientX: number, clientY: number): { x: number; y: number } | null {
    const svg = svgRef.current;
    if (!svg) return null;
    const rect = svg.getBoundingClientRect();
    if (rect.width === 0 || rect.height === 0) return null;
    const viewX = ((clientX - rect.left) / rect.width) * CANVAS_W;
    const viewY = ((clientY - rect.top) / rect.height) * CANVAS_H;
    return {
      x: (viewX - pan.x) / zoom,
      y: (viewY - pan.y) / zoom,
    };
  }

  function handleCanvasPointerDown(ev: ReactPointerEvent<SVGSVGElement>) {
    if (ev.button !== 0) return;
    ev.currentTarget.setPointerCapture(ev.pointerId);
    dragRef.current = {
      mode: 'pan',
      startX: ev.clientX,
      startY: ev.clientY,
      origX: pan.x,
      origY: pan.y,
    };
  }

  function handleNodePointerDown(ev: ReactPointerEvent<SVGGElement>, node: SimNode) {
    ev.stopPropagation();
    if (ev.button !== 0) return;
    svgRef.current?.setPointerCapture(ev.pointerId);
    node.pinned = true;
    dragRef.current = {
      mode: 'node',
      nodeId: node.id,
      moved: false,
      startX: ev.clientX,
      startY: ev.clientY,
    };
  }

  function handlePointerMove(ev: ReactPointerEvent<SVGSVGElement>) {
    const drag = dragRef.current;
    if (!drag) return;
    if (drag.mode === 'pan') {
      const svg = svgRef.current;
      if (!svg) return;
      const rect = svg.getBoundingClientRect();
      const scaleX = CANVAS_W / Math.max(1, rect.width);
      const scaleY = CANVAS_H / Math.max(1, rect.height);
      setPan({
        x: drag.origX + (ev.clientX - drag.startX) * scaleX,
        y: drag.origY + (ev.clientY - drag.startY) * scaleY,
      });
    } else if (drag.mode === 'node') {
      const dist = Math.hypot(ev.clientX - drag.startX, ev.clientY - drag.startY);
      if (dist > 4) drag.moved = true;
      const pt = clientToGraph(ev.clientX, ev.clientY);
      const node = simRef.current?.nodeMap.get(drag.nodeId);
      if (pt && node) {
        node.x = pt.x;
        node.y = pt.y;
        setSimVersion((v) => v + 1);
      }
    }
  }

  function handlePointerUp(ev: ReactPointerEvent<SVGSVGElement>) {
    const drag = dragRef.current;
    if (!drag) return;
    dragRef.current = null;
    try {
      ev.currentTarget.releasePointerCapture(ev.pointerId);
    } catch {
      // Capture may already be released.
    }
    if (drag.mode === 'node') {
      const node = simRef.current?.nodeMap.get(drag.nodeId);
      if (node) {
        node.pinned = false;
        if (!drag.moved) {
          activateNode(node);
        } else {
          kickRelaxLoop();
        }
      }
    }
  }

  function activateNode(node: SimNode) {
    if (node.nodeKind === 'memory' && node.memory) {
      onInspectMemory(node.memory.id);
    } else if (node.nodeKind === 'entity' && node.entity) {
      onSearchEntity(node.entity.canonical_name);
    }
  }

  function handleWheel(ev: ReactWheelEvent<SVGSVGElement>) {
    ev.preventDefault();
    const factor = ev.deltaY < 0 ? 1.12 : 0.89;
    setZoom((z) => Math.max(0.45, Math.min(2.6, Number((z * factor).toFixed(3)))));
  }

  function toggleEdgeKind(kind: EdgeKind) {
    setActiveEdgeKinds((prev) => {
      const next = new Set(prev);
      if (next.has(kind)) {
        next.delete(kind);
      } else {
        next.add(kind);
      }
      return next;
    });
  }

  return (
    <div className="space-y-3.5">
      {/* Top Sub-Mode & Bank Filter Row */}
      <div className="flex flex-wrap items-center justify-between gap-2.5">
        <SegmentedTabs
          value={subMode}
          onValueChange={setSubMode}
          options={[
            {
              value: 'graph',
              label: '联想星图',
              icon: <GraphNetworkIcon className="h-3.5 w-3.5" />,
            },
            {
              value: 'entities',
              label: '实体目录',
              icon: <EntityTagIcon className="h-3.5 w-3.5" />,
            },
          ]}
        />

        <div className="flex flex-wrap items-center gap-2">
          {subMode === 'entities' ? (
            <div className="relative w-44">
              <SearchIcon className="pointer-events-none absolute top-1/2 left-2.5 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
              <Input
                value={entityQuery}
                onChange={(ev) => setEntityQuery(ev.target.value)}
                placeholder="筛选实体或别名…"
                className="h-8 rounded-pill pl-8 text-xs"
              />
            </div>
          ) : (
            <button
              type="button"
              aria-pressed={includeEntities}
              onClick={() => setIncludeEntities((v) => !v)}
              className={cn(
                'inline-flex h-8 cursor-pointer items-center gap-1.5 rounded-pill px-2.5 text-2xs font-medium transition-colors outline-none',
                includeEntities
                  ? 'bg-accent-wash text-accent'
                  : 'bg-wash text-secondary hover:bg-wash-hover hover:text-primary',
              )}
            >
              <EntityTagIcon className="h-3 w-3" />
              <span>显示实体</span>
            </button>
          )}

          {banks.length > 0 ? (
            <Select
              value={selectedBank}
              onValueChange={onSelectBank}
              className="w-36 min-w-0"
              options={[
                { value: '__all__', label: '全部记忆库' },
                ...banks.map((b) => ({ value: b.bank, label: b.bank })),
              ]}
            />
          ) : null}
        </div>
      </div>

      {subMode === 'graph' ? (
        <div className="space-y-2.5">
          {/* Edge Family Filters */}
          <div className="flex flex-wrap items-center gap-1.5">
            {ALL_EDGE_KINDS.map((kind) => {
              const active = activeEdgeKinds.has(kind);
              const meta = EDGE_KIND_META[kind];
              return (
                <button
                  key={kind}
                  type="button"
                  aria-pressed={active}
                  onClick={() => toggleEdgeKind(kind)}
                  className={cn(
                    'inline-flex cursor-pointer items-center gap-1.5 rounded-pill px-2.5 py-0.5 text-2xs font-medium transition-colors outline-none',
                    active
                      ? 'bg-wash-hover text-primary'
                      : 'bg-wash text-muted opacity-65 hover:opacity-100',
                  )}
                >
                  <span>{meta.label}</span>
                </button>
              );
            })}
            {snapshot?.truncated ? (
              <span className="ml-auto text-2xs text-muted">
                已展示最近 {snapshot.nodes.length} / {snapshot.total_nodes} 个节点
              </span>
            ) : null}
          </div>

          {graphLoading && !snapshot ? (
            <Skeleton className="h-[440px] rounded-lg" />
          ) : !sim || sim.nodes.length === 0 ? (
            <div className="homie-row-luminous rounded-lg">
              <EmptyState
                icon={<GraphNetworkIcon className="h-7 w-7" />}
                label="当前范围暂无可构建的记忆关联"
                className="py-16"
              />
            </div>
          ) : (
            <div className="homie-row-luminous relative overflow-hidden rounded-lg">
              {/* Floating Hover Preview Pill */}
              {hoveredNode ? (
                <div className="homie-tactile pointer-events-none absolute top-3 left-3 z-10 max-w-[340px] rounded-md px-3 py-2 text-xs">
                  <div className="flex items-center gap-1.5">
                    <span
                      className={cn(
                        'h-2 w-2 shrink-0 rounded-pill',
                        hoveredNode.nodeKind === 'entity'
                          ? 'bg-chart-3'
                          : MEMORY_KIND_META[hoveredNode.memoryKind ?? 'world'].dotClass,
                      )}
                    />
                    <span className="font-medium text-primary">
                      {hoveredNode.nodeKind === 'entity'
                        ? hoveredNode.label
                        : MEMORY_KIND_META[hoveredNode.memoryKind ?? 'world'].label}
                    </span>
                    <span className="font-mono text-2xs text-muted">{hoveredNode.sublabel}</span>
                  </div>
                  {hoveredNode.memory ? (
                    <p className="mt-1 line-clamp-2 text-2xs leading-relaxed text-secondary">
                      {hoveredNode.memory.content}
                    </p>
                  ) : (
                    <p className="mt-0.5 text-2xs text-muted">
                      提及 {hoveredNode.entity?.mention_count ?? 0} 次 · 点击检索关联记忆
                    </p>
                  )}
                </div>
              ) : null}

              {/* Interactive SVG Force Graph */}
              <svg
                ref={svgRef}
                role="img"
                aria-label="记忆联想图谱"
                viewBox={`0 0 ${CANVAS_W} ${CANVAS_H}`}
                onPointerDown={handleCanvasPointerDown}
                onPointerMove={handlePointerMove}
                onPointerUp={handlePointerUp}
                onWheel={handleWheel}
                className="block h-[420px] w-full cursor-grab touch-none select-none active:cursor-grabbing"
              >
                <g transform={`translate(${pan.x} ${pan.y}) scale(${zoom})`}>
                  {/* Edges */}
                  {sim.links.map((link) => {
                    const src = sim.nodeMap.get(link.source);
                    const dst = sim.nodeMap.get(link.target);
                    if (!src || !dst) return null;
                    const highlighted =
                      !neighborSet ||
                      (neighborSet.has(link.source) && neighborSet.has(link.target));
                    const strokeClass =
                      link.edgeKind === 'mentions'
                        ? 'stroke-chart-3/50'
                        : EDGE_KIND_META[link.edgeKind].strokeClass;
                    const dashed = link.edgeKind === 'supersedes' || link.edgeKind === 'mentions';

                    return (
                      <line
                        key={link.id}
                        x1={src.x}
                        y1={src.y}
                        x2={dst.x}
                        y2={dst.y}
                        strokeWidth={highlighted && neighborSet ? 1.75 : 1.15}
                        strokeDasharray={dashed ? '4 3' : undefined}
                        className={cn(
                          strokeClass,
                          'transition-opacity duration-150',
                          highlighted ? 'opacity-75' : 'opacity-12',
                        )}
                      />
                    );
                  })}

                  {/* Nodes */}
                  <g role="listbox" aria-label="记忆节点">
                    {sim.nodes.map((node) => {
                      const highlighted = !neighborSet || neighborSet.has(node.id);
                      const isHovered = hoveredId === node.id;
                      const fillClass =
                        node.nodeKind === 'entity'
                          ? 'fill-chart-3'
                          : MEMORY_KIND_META[node.memoryKind ?? 'world'].fillClass;
                      const showText =
                        isHovered ||
                        (neighborSet !== null && highlighted) ||
                        node.nodeKind === 'entity' ||
                        sim.nodes.length <= 24 ||
                        node.degree >= 3;

                      return (
                        <g
                          key={node.id}
                          role="option"
                          aria-selected={isHovered}
                          tabIndex={0}
                          aria-label={node.label}
                          transform={`translate(${node.x} ${node.y})`}
                          onPointerEnter={() => setHoveredId(node.id)}
                          onPointerLeave={() =>
                            setHoveredId((prev) => (prev === node.id ? null : prev))
                          }
                          onPointerDown={(ev) => handleNodePointerDown(ev, node)}
                          onKeyDown={(ev) => {
                            if (ev.key === 'Enter' || ev.key === ' ') {
                              ev.preventDefault();
                              activateNode(node);
                            }
                          }}
                          className={cn(
                            'cursor-pointer transition-opacity duration-150 outline-none',
                            highlighted
                              ? node.historical
                                ? 'opacity-50'
                                : 'opacity-100'
                              : 'opacity-20',
                          )}
                        >
                          {node.memoryKind === 'observation' ? (
                            <circle
                              r={node.radius + 4}
                              className="fill-chart-2/18 stroke-chart-2/40"
                              strokeWidth={1}
                            />
                          ) : null}

                          {node.nodeKind === 'entity' ? (
                            <rect
                              x={-node.radius}
                              y={-node.radius}
                              width={node.radius * 2}
                              height={node.radius * 2}
                              rx={3.5}
                              transform="rotate(45)"
                              className={cn(
                                fillClass,
                                isHovered ? 'stroke-primary' : 'stroke-floating',
                              )}
                              strokeWidth={isHovered ? 2 : 1.5}
                            />
                          ) : (
                            <circle
                              r={node.radius}
                              className={cn(
                                fillClass,
                                isHovered ? 'stroke-primary' : 'stroke-floating',
                              )}
                              strokeWidth={isHovered ? 2 : 1.5}
                            />
                          )}

                          {showText ? (
                            <text
                              y={node.radius + 12}
                              textAnchor="middle"
                              className="pointer-events-none fill-secondary text-2xs font-medium"
                            >
                              {node.label}
                            </text>
                          ) : null}
                        </g>
                      );
                    })}
                  </g>
                </g>
              </svg>

              {/* Bottom-Left Compact Legend */}
              <div className="pointer-events-none absolute bottom-3 left-3 flex flex-wrap items-center gap-3 rounded-pill bg-floating/85 px-3 py-1 text-2xs text-secondary backdrop-blur-xs">
                {(['world', 'experience', 'observation'] as const).map((k) => (
                  <span key={k} className="inline-flex items-center gap-1">
                    <span className={cn('h-2 w-2 rounded-pill', MEMORY_KIND_META[k].dotClass)} />
                    <span>{MEMORY_KIND_META[k].label}</span>
                  </span>
                ))}
                {includeEntities ? (
                  <span className="inline-flex items-center gap-1">
                    <span className="h-2 w-2 rotate-45 rounded-xs bg-chart-3" />
                    <span>实体</span>
                  </span>
                ) : null}
              </div>

              {/* Bottom-Right Zoom Controls */}
              <div className="homie-tactile absolute right-3 bottom-3 flex items-center gap-0.5 rounded-pill p-0.5">
                <IconButton
                  label="缩小"
                  tooltipSide="top"
                  onClick={() => setZoom((z) => Math.max(0.45, Number((z * 0.85).toFixed(3))))}
                  className="h-6.5 w-6.5"
                >
                  <MinusIcon className="h-3 w-3" />
                </IconButton>
                <IconButton
                  label="复位视图"
                  tooltipSide="top"
                  onClick={() => {
                    setPan({ x: 0, y: 0 });
                    setZoom(1);
                  }}
                  className="h-6.5 w-6.5"
                >
                  <FocusResetIcon className="h-3 w-3" />
                </IconButton>
                <IconButton
                  label="放大"
                  tooltipSide="top"
                  onClick={() => setZoom((z) => Math.min(2.6, Number((z * 1.18).toFixed(3))))}
                  className="h-6.5 w-6.5"
                >
                  <PlusIcon className="h-3 w-3" />
                </IconButton>
              </div>
            </div>
          )}
        </div>
      ) : entityLoading && entities.length === 0 ? (
        <div className="space-y-2">
          <Skeleton className="h-14 rounded-lg" />
          <Skeleton className="h-14 rounded-lg" />
          <Skeleton className="h-14 rounded-lg" />
        </div>
      ) : entities.length === 0 ? (
        <div className="homie-row-luminous rounded-lg">
          <EmptyState
            icon={<EntityTagIcon className="h-7 w-7" />}
            label={entityQuery.trim() ? '没有匹配的实体' : '暂无已提取的规范化实体'}
            className="py-14"
          />
        </div>
      ) : (
        <div className="homie-row-luminous divide-y divide-hairline overflow-hidden rounded-lg">
          {entities.map((ent) => (
            <button
              key={ent.id}
              type="button"
              onClick={() => onSearchEntity(ent.canonical_name)}
              className="flex w-full cursor-pointer items-center justify-between gap-3 px-4 py-3 text-left transition-colors outline-none hover:bg-wash"
            >
              <div className="min-w-0">
                <div className="flex items-center gap-2">
                  <span className="truncate text-sm font-medium text-primary">
                    {ent.canonical_name}
                  </span>
                  <Badge tone="neutral">{ent.kind}</Badge>
                </div>
                {ent.aliases.length > 0 ? (
                  <p className="mt-0.5 truncate text-2xs text-muted">
                    别名：{ent.aliases.join(' · ')}
                  </p>
                ) : null}
              </div>
              <span className="shrink-0 font-mono text-2xs text-muted tabular-nums">
                {ent.mention_count} 次提及
              </span>
            </button>
          ))}
        </div>
      )}
    </div>
  );
}
