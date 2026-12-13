import {
  type MouseEvent as ReactMouseEvent,
  type PointerEvent as ReactPointerEvent,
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
  CloseIcon,
  EntityTagIcon,
  GraphNetworkIcon,
  MinusIcon,
  PlusIcon,
  SearchIcon,
} from '@/design/icons';
import {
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
  computeGraphBounds,
  type GraphSimulation,
  type SimNode,
  stepSimulation,
} from '@/features/extensions/views/memory/forceGraph';
import {
  fitCameraToBounds,
  focusCameraOnNode,
  type GraphCamera,
  type GraphPalette,
  hitTestNode,
  readGraphPalette,
  renderGraphCanvas,
  screenToWorld,
  zoomCameraAt,
} from '@/features/extensions/views/memory/graphCanvas';
import { MemoryEntitiesSubTab } from '@/features/extensions/views/memory/MemoryEntitiesSubTab';
import { MemoryGraphFocusCard } from '@/features/extensions/views/memory/MemoryGraphFocusCard';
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

const DRAG_THRESHOLD_PX = 6;
const DOUBLE_CLICK_MS = 320;

type DragGesture =
  | {
      mode: 'pan';
      startX: number;
      startY: number;
      origX: number;
      origY: number;
      moved: boolean;
    }
  | {
      mode: 'node';
      nodeId: string;
      startX: number;
      startY: number;
      moved: boolean;
    };

function computeTopologySignature(
  snapshot: MemoryGraphResponse,
  activeEdgeKinds: ReadonlySet<EdgeKind>,
  includeEntities: boolean,
): string {
  const nodeIds = snapshot.nodes.map((n) => n.id).join(',');
  const entityIds = includeEntities ? snapshot.entities.map((e) => e.id).join(',') : '';
  const edgeKinds = Array.from(activeEdgeKinds).sort().join(',');
  return `${nodeIds}|${entityIds}|${edgeKinds}|${snapshot.edges.length}|${snapshot.memory_entities.length}`;
}

/**
 * L1.5 Associative Memory Graph (`memory.graph`) & Canonical Entity Directory
 * (`memory.entity.list`).
 *
 * Uses a zero-dependency High-DPI HTML5 Canvas 2D constellation engine with open-world physics,
 * cursor-anchored continuous zoom (`passive: false` wheel), live elastic node dragging,
 * screen-space AABB collision-culled Zoom-LOD labels, and an interactive in-graph focus card.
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
  const [locateQuery, setLocateQuery] = useState('');

  // Graph data & discrete React UI state (high-frequency camera/physics stay strictly imperative)
  const [snapshot, setSnapshot] = useState<MemoryGraphResponse | null>(null);
  const [graphLoading, setGraphLoading] = useState(false);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const [hoveredId, setHoveredId] = useState<string | null>(null);
  const [zoomPercent, setZoomPercent] = useState(100);
  const [simRevision, setSimRevision] = useState(0);

  // Imperative 60/120fps canvas controller refs
  const containerRef = useRef<HTMLDivElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const simRef = useRef<GraphSimulation | null>(null);
  const lastTopologySigRef = useRef<string | null>(null);
  const cameraRef = useRef<GraphCamera>({ x: 0, y: 0, scale: 1 });
  const targetCameraRef = useRef<GraphCamera | null>(null);
  const sizeRef = useRef<{ width: number; height: number; dpr: number }>({
    width: 720,
    height: 460,
    dpr: 1,
  });
  const hasMeasuredRef = useRef(false);
  const paletteRef = useRef<GraphPalette>(readGraphPalette());
  const selectedIdRef = useRef<string | null>(null);
  const hoveredIdRef = useRef<string | null>(null);
  const searchMatchesRef = useRef<ReadonlySet<string> | null>(null);
  const dragRef = useRef<DragGesture | null>(null);
  const relaxTicksRef = useRef(0);
  const rafRef = useRef<number | null>(null);
  const lastTapRef = useRef<{ nodeId: string; at: number } | null>(null);
  const zoomPercentRef = useRef(100);

  const graphReqIdRef = useRef(0);
  const entityReqIdRef = useRef(0);

  // Entity directory state
  const [entities, setEntities] = useState<EntitySummary[]>([]);
  const [entityQuery, setEntityQuery] = useState('');
  const [debouncedEntityQuery, setDebouncedEntityQuery] = useState('');
  const [entityLoading, setEntityLoading] = useState(false);

  useEffect(() => {
    const timer = window.setTimeout(() => setDebouncedEntityQuery(entityQuery.trim()), 200);
    return () => window.clearTimeout(timer);
  }, [entityQuery]);

  const syncZoomBadge = useCallback((scale: number) => {
    const pct = Math.round(scale * 100);
    if (pct !== zoomPercentRef.current) {
      zoomPercentRef.current = pct;
      setZoomPercent(pct);
    }
  }, []);

  const drawFrame = useCallback(() => {
    const canvas = canvasRef.current;
    const sim = simRef.current;
    if (!canvas || !sim) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;
    const { width, height, dpr } = sizeRef.current;
    if (width <= 0 || height <= 0) return;

    renderGraphCanvas(ctx, {
      sim,
      camera: cameraRef.current,
      palette: paletteRef.current,
      width,
      height,
      dpr,
      selectedId: selectedIdRef.current,
      hoveredId: hoveredIdRef.current,
      draggingId: dragRef.current?.mode === 'node' ? dragRef.current.nodeId : null,
      searchMatches: searchMatchesRef.current,
    });
  }, []);

  const scheduleFrame = useCallback(() => {
    if (rafRef.current !== null) return;
    const tick = () => {
      rafRef.current = null;
      const sim = simRef.current;
      let needsAnother = false;

      if (sim) {
        const drag = dragRef.current;
        if (drag?.mode === 'node' && drag.moved) {
          stepSimulation(sim, { alpha: 0.24, liveDrag: true });
          needsAnother = true;
        } else if (relaxTicksRef.current > 0) {
          const energy = stepSimulation(sim, { alpha: 0.2, liveDrag: false });
          relaxTicksRef.current -= 1;
          if (energy > 0.035 && relaxTicksRef.current > 0) {
            needsAnother = true;
          } else {
            relaxTicksRef.current = 0;
          }
        }
      }

      const target = targetCameraRef.current;
      if (target) {
        const cur = cameraRef.current;
        const ease = 0.22;
        const nx = cur.x + (target.x - cur.x) * ease;
        const ny = cur.y + (target.y - cur.y) * ease;
        const ns = cur.scale + (target.scale - cur.scale) * ease;
        if (
          Math.abs(target.x - nx) < 0.45 &&
          Math.abs(target.y - ny) < 0.45 &&
          Math.abs(target.scale - ns) < 0.0025
        ) {
          cameraRef.current = target;
          targetCameraRef.current = null;
        } else {
          cameraRef.current = { x: nx, y: ny, scale: ns };
          needsAnother = true;
        }
        syncZoomBadge(cameraRef.current.scale);
      }

      drawFrame();

      if (needsAnother) {
        rafRef.current = window.requestAnimationFrame(tick);
      }
    };
    rafRef.current = window.requestAnimationFrame(tick);
  }, [drawFrame, syncZoomBadge]);

  useEffect(
    () => () => {
      if (rafRef.current !== null) {
        window.cancelAnimationFrame(rafRef.current);
        rafRef.current = null;
      }
    },
    [],
  );

  // Sync skin/theme CSS variables immediately whenever user switches Light/Dark or Ivory/Glass.
  useEffect(() => {
    if (typeof document === 'undefined') return;
    paletteRef.current = readGraphPalette();
    const observer = new MutationObserver(() => {
      paletteRef.current = readGraphPalette();
      scheduleFrame();
    });
    observer.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['data-theme', 'data-skin'],
    });
    return () => observer.disconnect();
  }, [scheduleFrame]);

  const hasGraph = simRevision > 0 && Boolean(simRef.current && simRef.current.nodes.length > 0);

  // Keep canvas backing store 1:1 with live container CSS dimensions & Retina DPR.
  useEffect(() => {
    if (subMode !== 'graph' || !hasGraph) return;
    const container = containerRef.current;
    const canvas = canvasRef.current;
    if (!container || !canvas) return;

    const syncCanvasSize = () => {
      const rect = container.getBoundingClientRect();
      if (rect.width <= 0 || rect.height <= 0) return;
      const dpr = Math.min(window.devicePixelRatio || 1, 2.5);
      const prev = sizeRef.current;
      const isFirstMeasure = !hasMeasuredRef.current;
      hasMeasuredRef.current = true;
      sizeRef.current = { width: rect.width, height: rect.height, dpr };
      canvas.width = Math.round(rect.width * dpr);
      canvas.height = Math.round(rect.height * dpr);
      if (simRef.current) {
        if (isFirstMeasure) {
          const fitted = fitCameraToBounds(
            computeGraphBounds(simRef.current),
            rect.width,
            rect.height,
            48,
          );
          cameraRef.current = fitted;
          syncZoomBadge(fitted.scale);
        } else if (prev.width > 0 && prev.height > 0) {
          cameraRef.current = {
            ...cameraRef.current,
            x: cameraRef.current.x + (rect.width - prev.width) * 0.5,
            y: cameraRef.current.y + (rect.height - prev.height) * 0.5,
          };
        }
      }
      scheduleFrame();
    };

    syncCanvasSize();
    const ro = new ResizeObserver(syncCanvasSize);
    ro.observe(container);
    return () => {
      hasMeasuredRef.current = false;
      ro.disconnect();
    };
  }, [hasGraph, scheduleFrame, subMode, syncZoomBadge]);

  const loadGraph = useCallback(async () => {
    const reqId = ++graphReqIdRef.current;
    if (!namespace) {
      setSnapshot(null);
      setGraphLoading(false);
      return;
    }
    setGraphLoading(true);
    try {
      const res = await callExtensionJson<MemoryGraphResponse>(namespace, 'graph', {
        bank: selectedBank === '__all__' ? undefined : selectedBank,
        max_nodes: 120,
      });
      if (reqId !== graphReqIdRef.current) return;
      setSnapshot(res);
    } catch (err) {
      if (reqId === graphReqIdRef.current) {
        toast.error(formatBridgeError(err));
      }
    } finally {
      if (reqId === graphReqIdRef.current) {
        setGraphLoading(false);
      }
    }
  }, [namespace, selectedBank]);

  const loadEntities = useCallback(async () => {
    const reqId = ++entityReqIdRef.current;
    if (!namespace) {
      setEntities([]);
      setEntityLoading(false);
      return;
    }
    setEntityLoading(true);
    try {
      const res = await callExtensionJson<MemoryEntityListResponse>(namespace, 'entity.list', {
        bank: selectedBank === '__all__' ? undefined : selectedBank,
        query: debouncedEntityQuery || undefined,
        active_only: true,
        limit: 100,
      });
      if (reqId !== entityReqIdRef.current) return;
      setEntities(res.entities);
    } catch (err) {
      if (reqId === entityReqIdRef.current) {
        toast.error(formatBridgeError(err));
      }
    } finally {
      if (reqId === entityReqIdRef.current) {
        setEntityLoading(false);
      }
    }
  }, [debouncedEntityQuery, namespace, selectedBank]);

  useEffect(() => {
    void refreshTick;
    if (subMode === 'graph') {
      void loadGraph();
      return () => {
        graphReqIdRef.current += 1;
      };
    }
    void loadEntities();
    return () => {
      entityReqIdRef.current += 1;
    };
  }, [loadEntities, loadGraph, refreshTick, subMode]);

  // Rebuild open-world constellation only when topology/filters actually change so background
  // refresh signals preserve user camera zoom/pan and active node focus.
  useEffect(() => {
    if (!snapshot || snapshot.nodes.length === 0) {
      lastTopologySigRef.current = null;
      relaxTicksRef.current = 0;
      targetCameraRef.current = null;
      dragRef.current = null;
      simRef.current = null;
      selectedIdRef.current = null;
      hoveredIdRef.current = null;
      setSelectedId(null);
      setHoveredId(null);
      setSimRevision((v) => v + 1);
      return;
    }

    const nextSig = computeTopologySignature(snapshot, activeEdgeKinds, includeEntities);
    if (nextSig === lastTopologySigRef.current && simRef.current) {
      // Refresh node payloads in-place without disturbing positions, camera, or selection.
      const memById = new Map(snapshot.nodes.map((m) => [m.id, m]));
      const entById = new Map(snapshot.entities.map((e) => [`entity:${e.id}`, e]));
      for (const node of simRef.current.nodes) {
        if (node.nodeKind === 'memory') {
          const fresh = memById.get(node.id);
          if (fresh) node.memory = fresh;
        } else {
          const fresh = entById.get(node.id);
          if (fresh) node.entity = fresh;
        }
      }
      scheduleFrame();
      return;
    }

    lastTopologySigRef.current = nextSig;
    relaxTicksRef.current = 0;
    targetCameraRef.current = null;
    dragRef.current = null;

    const sim = buildGraphSimulation(snapshot, {
      activeEdgeKinds,
      includeEntities,
    });
    simRef.current = sim;

    const prevSelected = selectedIdRef.current;
    const keepSelected = prevSelected && sim.nodeMap.has(prevSelected) ? prevSelected : null;
    selectedIdRef.current = keepSelected;
    hoveredIdRef.current = null;
    setSelectedId(keepSelected);
    setHoveredId(null);

    const { width, height } = sizeRef.current;
    const fitted = fitCameraToBounds(computeGraphBounds(sim), width, height, 48);
    cameraRef.current = fitted;
    syncZoomBadge(fitted.scale);
    setSimRevision((v) => v + 1);
    scheduleFrame();
  }, [activeEdgeKinds, includeEntities, scheduleFrame, snapshot, syncZoomBadge]);

  const searchMatchList = useMemo(() => {
    void simRevision;
    const sim = simRef.current;
    const q = locateQuery.trim().toLowerCase();
    if (!sim || !q) return null;
    return sim.labelOrder.filter((n) => n.searchText.includes(q));
  }, [locateQuery, simRevision]);

  useEffect(() => {
    searchMatchesRef.current = searchMatchList ? new Set(searchMatchList.map((n) => n.id)) : null;
    scheduleFrame();
  }, [scheduleFrame, searchMatchList]);

  useEffect(() => {
    selectedIdRef.current = selectedId;
    scheduleFrame();
  }, [scheduleFrame, selectedId]);

  useEffect(() => {
    hoveredIdRef.current = hoveredId;
    scheduleFrame();
  }, [hoveredId, scheduleFrame]);

  // Capture-phase Escape unlocks selection or clears locate query before PanelSurface's hide handler.
  useEffect(() => {
    if (subMode !== 'graph') return;
    function onKeyDown(ev: KeyboardEvent) {
      if (ev.key !== 'Escape') return;
      if (selectedIdRef.current) {
        ev.preventDefault();
        ev.stopPropagation();
        setSelectedId(null);
      } else if (locateQuery) {
        ev.preventDefault();
        ev.stopPropagation();
        setLocateQuery('');
      }
    }
    window.addEventListener('keydown', onKeyDown, true);
    return () => window.removeEventListener('keydown', onKeyDown, true);
  }, [locateQuery, subMode]);

  // Native non-passive wheel listener: locks page scroll & executes smooth cursor-anchored zoom.
  useEffect(() => {
    if (subMode !== 'graph' || !hasGraph) return;
    const canvas = canvasRef.current;
    if (!canvas) return;

    const handleNativeWheel = (ev: WheelEvent) => {
      ev.preventDefault();
      ev.stopPropagation();
      if (!simRef.current) return;

      const rect = canvas.getBoundingClientRect();
      const sx = ev.clientX - rect.left;
      const sy = ev.clientY - rect.top;

      let dy = ev.deltaY;
      if (ev.deltaMode === 1) dy *= 24;
      else if (ev.deltaMode === 2) dy *= rect.height * 0.5;

      const factor = ev.ctrlKey
        ? Math.exp(-Math.max(-60, Math.min(60, dy)) * 0.012)
        : Math.exp(-Math.max(-90, Math.min(90, dy)) * 0.0042);

      targetCameraRef.current = null;
      cameraRef.current = zoomCameraAt(cameraRef.current, sx, sy, factor);
      syncZoomBadge(cameraRef.current.scale);
      scheduleFrame();
    };

    canvas.addEventListener('wheel', handleNativeWheel, { passive: false });
    return () => canvas.removeEventListener('wheel', handleNativeWheel);
  }, [hasGraph, scheduleFrame, subMode, syncZoomBadge]);

  const animateFitToView = useCallback(() => {
    const sim = simRef.current;
    if (!sim) return;
    const { width, height } = sizeRef.current;
    targetCameraRef.current = fitCameraToBounds(computeGraphBounds(sim), width, height, 48);
    scheduleFrame();
  }, [scheduleFrame]);

  const zoomAtCenter = useCallback(
    (factor: number) => {
      const { width, height } = sizeRef.current;
      targetCameraRef.current = null;
      cameraRef.current = zoomCameraAt(cameraRef.current, width * 0.5, height * 0.5, factor);
      syncZoomBadge(cameraRef.current.scale);
      scheduleFrame();
    },
    [scheduleFrame, syncZoomBadge],
  );

  const selectAndFocusNode = useCallback(
    (nodeId: string, flyTo = true) => {
      const sim = simRef.current;
      const node = sim?.nodeMap.get(nodeId);
      if (!node) return;
      setSelectedId(nodeId);
      if (flyTo) {
        const { width, height } = sizeRef.current;
        targetCameraRef.current = focusCameraOnNode(node, cameraRef.current.scale, width, height);
      }
      scheduleFrame();
    },
    [scheduleFrame],
  );

  function getPrioritySet(): ReadonlySet<string> | null {
    const sim = simRef.current;
    if (!sim) return null;
    const focus = selectedIdRef.current;
    if (!focus) return searchMatchesRef.current;
    const set = new Set<string>([focus]);
    const neigh = sim.neighbors.get(focus);
    if (neigh) {
      for (const id of neigh) set.add(id);
    }
    return set;
  }

  function handlePointerDown(ev: ReactPointerEvent<HTMLCanvasElement>) {
    if (ev.button !== 0 || !simRef.current) return;
    const canvas = canvasRef.current;
    if (!canvas) return;
    const rect = canvas.getBoundingClientRect();
    const sx = ev.clientX - rect.left;
    const sy = ev.clientY - rect.top;

    targetCameraRef.current = null;
    const hit = hitTestNode(simRef.current, cameraRef.current, sx, sy, getPrioritySet());
    canvas.setPointerCapture(ev.pointerId);
    canvas.style.cursor = 'grabbing';

    if (hit) {
      hit.pinned = true;
      dragRef.current = {
        mode: 'node',
        nodeId: hit.id,
        startX: ev.clientX,
        startY: ev.clientY,
        moved: false,
      };
    } else {
      dragRef.current = {
        mode: 'pan',
        startX: ev.clientX,
        startY: ev.clientY,
        origX: cameraRef.current.x,
        origY: cameraRef.current.y,
        moved: false,
      };
    }
  }

  function handlePointerMove(ev: ReactPointerEvent<HTMLCanvasElement>) {
    const canvas = canvasRef.current;
    const sim = simRef.current;
    if (!canvas || !sim) return;
    const rect = canvas.getBoundingClientRect();
    const sx = ev.clientX - rect.left;
    const sy = ev.clientY - rect.top;

    const drag = dragRef.current;
    if (!drag) {
      const hit = hitTestNode(sim, cameraRef.current, sx, sy, getPrioritySet());
      const nextHover = hit?.id ?? null;
      canvas.style.cursor = hit ? 'pointer' : 'grab';
      if (nextHover !== hoveredIdRef.current) {
        hoveredIdRef.current = nextHover;
        setHoveredId(nextHover);
        scheduleFrame();
      }
      return;
    }

    const dist = Math.hypot(ev.clientX - drag.startX, ev.clientY - drag.startY);
    if (dist > DRAG_THRESHOLD_PX) {
      drag.moved = true;
    }

    if (drag.mode === 'pan') {
      cameraRef.current = {
        ...cameraRef.current,
        x: drag.origX + (ev.clientX - drag.startX),
        y: drag.origY + (ev.clientY - drag.startY),
      };
      scheduleFrame();
    } else if (drag.mode === 'node' && drag.moved) {
      const node = sim.nodeMap.get(drag.nodeId);
      if (node) {
        const world = screenToWorld(sx, sy, cameraRef.current);
        node.x = world.x;
        node.y = world.y;
        node.vx = 0;
        node.vy = 0;
        scheduleFrame();
      }
    }
  }

  function handlePointerUp(ev: ReactPointerEvent<HTMLCanvasElement>) {
    const canvas = canvasRef.current;
    const drag = dragRef.current;
    if (!drag) return;
    dragRef.current = null;
    if (canvas) {
      try {
        canvas.releasePointerCapture(ev.pointerId);
      } catch {
        // Capture already released.
      }
    }

    const sim = simRef.current;
    if (drag.mode === 'node' && sim) {
      const node = sim.nodeMap.get(drag.nodeId);
      if (node) {
        node.pinned = false;
        if (!drag.moved) {
          const now = performance.now();
          const isDouble =
            lastTapRef.current !== null &&
            lastTapRef.current.nodeId === node.id &&
            now - lastTapRef.current.at < DOUBLE_CLICK_MS;
          lastTapRef.current = { nodeId: node.id, at: now };

          if (isDouble && node.nodeKind === 'memory' && node.memory) {
            lastTapRef.current = null;
            onInspectMemory(node.memory.id);
          } else {
            setSelectedId((prev) => (prev === node.id ? null : node.id));
          }
        } else {
          relaxTicksRef.current = 26;
          scheduleFrame();
        }
      }
    } else if (drag.mode === 'pan' && !drag.moved) {
      setSelectedId(null);
    }

    if (canvas && sim) {
      const rect = canvas.getBoundingClientRect();
      const hit = hitTestNode(
        sim,
        cameraRef.current,
        ev.clientX - rect.left,
        ev.clientY - rect.top,
        getPrioritySet(),
      );
      canvas.style.cursor = hit ? 'pointer' : 'grab';
    }
  }

  function handlePointerLeave() {
    if (dragRef.current) return;
    if (hoveredIdRef.current !== null) {
      hoveredIdRef.current = null;
      setHoveredId(null);
      scheduleFrame();
    }
  }

  function handleDoubleClick(ev: ReactMouseEvent<HTMLCanvasElement>) {
    const canvas = canvasRef.current;
    const sim = simRef.current;
    if (!canvas || !sim) return;
    const rect = canvas.getBoundingClientRect();
    const hit = hitTestNode(
      sim,
      cameraRef.current,
      ev.clientX - rect.left,
      ev.clientY - rect.top,
      getPrioritySet(),
    );
    if (!hit) {
      animateFitToView();
    }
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

  const sim = simRef.current;
  const selectedNode: SimNode | null =
    selectedId && sim ? (sim.nodeMap.get(selectedId) ?? null) : null;
  const hoveredNode: SimNode | null =
    !selectedNode && hoveredId && sim ? (sim.nodeMap.get(hoveredId) ?? null) : null;

  const selectedNeighbors = useMemo(() => {
    void simRevision;
    if (!selectedNode || !sim) return [];
    const ids = sim.neighbors.get(selectedNode.id);
    if (!ids) return [];
    const list: SimNode[] = [];
    for (const id of ids) {
      const n = sim.nodeMap.get(id);
      if (n) list.push(n);
    }
    list.sort((a, b) => b.degree - a.degree);
    return list;
  }, [selectedNode, sim, simRevision]);

  return (
    <div className="space-y-3">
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
            <>
              <div className="relative w-40">
                <SearchIcon className="pointer-events-none absolute top-1/2 left-2.5 h-3.5 w-3.5 -translate-y-1/2 text-muted" />
                <Input
                  value={locateQuery}
                  onChange={(ev) => setLocateQuery(ev.target.value)}
                  onKeyDown={(ev) => {
                    if (ev.key === 'Enter' && searchMatchList && searchMatchList.length > 0) {
                      const first = searchMatchList[0];
                      if (first) selectAndFocusNode(first.id, true);
                    }
                  }}
                  placeholder="定位节点…"
                  className="h-8 rounded-pill pr-7 pl-8 text-xs"
                />
                {locateQuery ? (
                  <button
                    type="button"
                    aria-label="清空定位"
                    onClick={() => setLocateQuery('')}
                    className="absolute top-1/2 right-2 flex h-4 w-4 -translate-y-1/2 cursor-pointer items-center justify-center rounded-pill text-muted outline-none hover:text-primary"
                  >
                    <CloseIcon className="h-2.5 w-2.5" />
                  </button>
                ) : null}
              </div>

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
            </>
          )}

          {banks.length > 0 ? (
            <Select
              value={selectedBank}
              onValueChange={onSelectBank}
              label="记忆库"
              align="end"
              className="w-36 shrink-0"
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
                      : 'bg-wash text-muted opacity-60 hover:opacity-100',
                  )}
                >
                  <span className={cn('h-1.5 w-1.5 rounded-pill', meta.dotClass)} />
                  <span>{meta.label}</span>
                </button>
              );
            })}

            {searchMatchList ? (
              <span className="ml-auto text-2xs text-accent tabular-nums">
                命中 {searchMatchList.length} 个节点
                {searchMatchList.length > 0 ? ' · Enter 聚焦' : ''}
              </span>
            ) : sim && sim.nodes.length > 0 ? (
              <span className="ml-auto text-2xs text-muted tabular-nums">
                {sim.nodes.length} 节点 · {sim.links.length} 关联
                {snapshot?.truncated
                  ? ` (最近 ${snapshot.nodes.length}/${snapshot.total_nodes})`
                  : ''}
              </span>
            ) : null}
          </div>

          {graphLoading && !snapshot ? (
            <Skeleton className="h-[460px] rounded-lg" />
          ) : !sim || sim.nodes.length === 0 ? (
            <div className="homie-row-luminous rounded-lg">
              <EmptyState
                icon={<GraphNetworkIcon className="h-7 w-7" />}
                label="当前范围暂无可构建的记忆关联"
                className="py-16"
              />
            </div>
          ) : (
            <div
              ref={containerRef}
              className="homie-row-luminous relative h-[clamp(420px,calc(100vh-236px),680px)] overflow-hidden rounded-lg"
            >
              <canvas
                ref={canvasRef}
                role="img"
                aria-label="记忆联想星图"
                onPointerDown={handlePointerDown}
                onPointerMove={handlePointerMove}
                onPointerUp={handlePointerUp}
                onPointerCancel={handlePointerUp}
                onPointerLeave={handlePointerLeave}
                onDoubleClick={handleDoubleClick}
                className="block h-full w-full cursor-grab touch-none select-none"
              />

              <MemoryGraphFocusCard
                selectedNode={selectedNode}
                hoveredNode={hoveredNode}
                selectedNeighbors={selectedNeighbors}
                onClearSelection={() => setSelectedId(null)}
                onFocusNode={(nodeId) => selectAndFocusNode(nodeId, true)}
                onInspectMemory={onInspectMemory}
                onSearchEntity={onSearchEntity}
              />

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

              <div className="homie-tactile absolute right-3 bottom-3 flex items-center gap-0.5 rounded-pill p-0.5">
                <IconButton
                  label="缩小"
                  tooltipSide="top"
                  onClick={() => zoomAtCenter(0.8)}
                  className="h-6.5 w-6.5"
                >
                  <MinusIcon className="h-3 w-3" />
                </IconButton>
                <button
                  type="button"
                  title="复位居中（双击空白亦可）"
                  aria-label="复位居中"
                  onClick={animateFitToView}
                  className="inline-flex h-6.5 min-w-11 cursor-pointer items-center justify-center rounded-pill px-1.5 font-mono text-2xs text-secondary tabular-nums transition-colors outline-none hover:bg-wash-hover hover:text-primary"
                >
                  {zoomPercent}%
                </button>
                <IconButton
                  label="放大"
                  tooltipSide="top"
                  onClick={() => zoomAtCenter(1.25)}
                  className="h-6.5 w-6.5"
                >
                  <PlusIcon className="h-3 w-3" />
                </IconButton>
              </div>
            </div>
          )}
        </div>
      ) : (
        <MemoryEntitiesSubTab
          entities={entities}
          loading={entityLoading}
          query={entityQuery}
          onSearchEntity={onSearchEntity}
        />
      )}
    </div>
  );
}
