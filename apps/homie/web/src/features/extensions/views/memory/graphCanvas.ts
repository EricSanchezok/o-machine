import type {
  GraphBounds,
  GraphSimulation,
  SimLink,
  SimNode,
} from '@/features/extensions/views/memory/forceGraph';
import { EDGE_KIND_META, MEMORY_KIND_META } from '@/features/extensions/views/memory/types';

export interface GraphCamera {
  /** World origin `(0, 0)` screen-space X offset in CSS pixels. */
  x: number;
  /** World origin `(0, 0)` screen-space Y offset in CSS pixels. */
  y: number;
  /** Uniform zoom scale (`MIN_GRAPH_ZOOM..=MAX_GRAPH_ZOOM`). */
  scale: number;
}

export interface GraphPalette {
  vars: Record<string, string>;
  accent: string;
  inkPrimary: string;
  inkSecondary: string;
  inkMuted: string;
  floating: string;
  hairline: string;
  entityColor: string;
  insightColor: string;
  fontSans: string;
}

export interface GraphRenderState {
  sim: GraphSimulation;
  camera: GraphCamera;
  palette: GraphPalette;
  width: number;
  height: number;
  dpr: number;
  selectedId: string | null;
  hoveredId: string | null;
  draggingId: string | null;
  searchMatches: ReadonlySet<string> | null;
}

export const MIN_GRAPH_ZOOM = 0.25;
export const MAX_GRAPH_ZOOM = 3.8;

const PALETTE_KEYS = [
  '--chart-1',
  '--chart-2',
  '--chart-3',
  '--chart-4',
  '--chart-5',
  '--accent',
  '--ink-primary',
  '--ink-secondary',
  '--ink-muted',
  '--surface-floating',
  '--border-hairline',
  '--font-sans',
] as const;

/** Reads live skin-aware colors and fonts strictly from `:root` CSS custom properties. */
export function readGraphPalette(): GraphPalette {
  const vars: Record<string, string> = {};
  if (typeof window !== 'undefined' && typeof document !== 'undefined') {
    const style = window.getComputedStyle(document.documentElement);
    for (const key of PALETTE_KEYS) {
      const value = style.getPropertyValue(key).trim();
      if (value) vars[key] = value;
    }
  }
  const inkPrimary = vars['--ink-primary'] ?? 'currentColor';
  return {
    vars,
    accent: vars['--accent'] ?? inkPrimary,
    inkPrimary,
    inkSecondary: vars['--ink-secondary'] ?? inkPrimary,
    inkMuted: vars['--ink-muted'] ?? inkPrimary,
    floating: vars['--surface-floating'] ?? 'canvas',
    hairline: vars['--border-hairline'] ?? inkPrimary,
    entityColor: vars['--chart-3'] ?? inkPrimary,
    insightColor: vars['--chart-2'] ?? inkPrimary,
    fontSans: vars['--font-sans'] ?? 'system-ui, sans-serif',
  };
}

export function screenToWorld(sx: number, sy: number, cam: GraphCamera): { x: number; y: number } {
  return {
    x: (sx - cam.x) / cam.scale,
    y: (sy - cam.y) / cam.scale,
  };
}

export function worldToScreen(wx: number, wy: number, cam: GraphCamera): { x: number; y: number } {
  return {
    x: wx * cam.scale + cam.x,
    y: wy * cam.scale + cam.y,
  };
}

/** Zooms camera smoothly while keeping the world point under `(sx, sy)` locked at 0px drift. */
export function zoomCameraAt(
  cam: GraphCamera,
  sx: number,
  sy: number,
  factor: number,
): GraphCamera {
  const nextScale = Math.max(MIN_GRAPH_ZOOM, Math.min(MAX_GRAPH_ZOOM, cam.scale * factor));
  const ratio = nextScale / cam.scale;
  return {
    x: sx - (sx - cam.x) * ratio,
    y: sy - (sy - cam.y) * ratio,
    scale: nextScale,
  };
}

/** Computes a centered Fit-to-View camera enclosing `bounds` inside `(viewW, viewH)`. */
export function fitCameraToBounds(
  bounds: GraphBounds,
  viewW: number,
  viewH: number,
  padding = 48,
): GraphCamera {
  const availW = Math.max(80, viewW - padding * 2);
  const availH = Math.max(80, viewH - padding * 2);
  const rawScale = Math.min(availW / bounds.width, availH / bounds.height);
  const scale = Math.max(0.35, Math.min(1.3, rawScale));
  return {
    x: viewW * 0.5 - bounds.centerX * scale,
    y: viewH * 0.5 - bounds.centerY * scale,
    scale,
  };
}

/** Computes a calm focus camera centered slightly right-of-center to leave room for the focus card. */
export function focusCameraOnNode(
  node: SimNode,
  currentScale: number,
  viewW: number,
  viewH: number,
): GraphCamera {
  const scale = Math.max(1.05, Math.min(1.65, currentScale));
  const targetScreenX = viewW > 640 ? viewW * 0.56 : viewW * 0.5;
  return {
    x: targetScreenX - node.x * scale,
    y: viewH * 0.5 - node.y * scale,
    scale,
  };
}

/**
 * Finds the nearest interactive node under screen point `(sx, sy)` with a generous minimum
 * `17px` screen-space hit radius so picking nodes in dense clusters feels effortless.
 */
export function hitTestNode(
  sim: GraphSimulation,
  cam: GraphCamera,
  sx: number,
  sy: number,
  prioritySet: ReadonlySet<string> | null,
): SimNode | null {
  const world = screenToWorld(sx, sy, cam);
  const minHitWorld = 17 / cam.scale;
  let bestNode: SimNode | null = null;
  let bestScore = Number.POSITIVE_INFINITY;

  for (const node of sim.nodes) {
    const hitR = Math.max(node.radius + 5, minHitWorld);
    const dx = world.x - node.x;
    const dy = world.y - node.y;
    const distSq = dx * dx + dy * dy;
    if (distSq > hitR * hitR) continue;
    const bias = prioritySet?.has(node.id) ? 0.78 : 1;
    const score = distSq * bias;
    if (score < bestScore) {
      bestScore = score;
      bestNode = node;
    }
  }
  return bestNode;
}

function resolveNodeColor(node: SimNode, palette: GraphPalette): string {
  if (node.nodeKind === 'entity') return palette.entityColor;
  const meta = MEMORY_KIND_META[node.memoryKind ?? 'world'];
  return palette.vars[meta.colorVar] ?? palette.inkPrimary;
}

function resolveLinkColor(link: SimLink, palette: GraphPalette): string {
  if (link.edgeKind === 'mentions') return palette.entityColor;
  const meta = EDGE_KIND_META[link.edgeKind];
  return palette.vars[meta.colorVar] ?? palette.inkMuted;
}

function traceRoundedRect(
  ctx: CanvasRenderingContext2D,
  x: number,
  y: number,
  w: number,
  h: number,
  r: number,
) {
  const radius = Math.min(r, w * 0.5, h * 0.5);
  ctx.beginPath();
  ctx.moveTo(x + radius, y);
  ctx.arcTo(x + w, y, x + w, y + h, radius);
  ctx.arcTo(x + w, y + h, x, y + h, radius);
  ctx.arcTo(x, y + h, x, y, radius);
  ctx.arcTo(x, y, x + w, y, radius);
  ctx.closePath();
}

function traceDiamond(ctx: CanvasRenderingContext2D, cx: number, cy: number, r: number) {
  ctx.save();
  ctx.translate(cx, cy);
  ctx.rotate(Math.PI / 4);
  const side = r * 1.56;
  traceRoundedRect(ctx, -side * 0.5, -side * 0.5, side, side, Math.min(3.5, side * 0.25));
  ctx.restore();
}

function drawSpatialDotGrid(
  ctx: CanvasRenderingContext2D,
  cam: GraphCamera,
  width: number,
  height: number,
  palette: GraphPalette,
) {
  const worldStep = cam.scale < 0.55 ? 88 : cam.scale > 1.65 ? 28 : 48;
  const screenStep = worldStep * cam.scale;
  if (screenStep < 14) return;

  const startX = ((cam.x % screenStep) + screenStep) % screenStep;
  const startY = ((cam.y % screenStep) + screenStep) % screenStep;

  ctx.save();
  ctx.fillStyle = palette.inkMuted;
  ctx.globalAlpha = Math.min(0.16, Math.max(0.06, (screenStep - 14) / 180));
  for (let x = startX; x < width; x += screenStep) {
    for (let y = startY; y < height; y += screenStep) {
      ctx.fillRect(x - 0.75, y - 0.75, 1.5, 1.5);
    }
  }
  ctx.restore();
}

function drawLink(
  ctx: CanvasRenderingContext2D,
  link: SimLink,
  src: SimNode,
  dst: SimNode,
  color: string,
  alpha: number,
  screenLineWidth: number,
  scale: number,
) {
  const dashed = link.edgeKind === 'supersedes' || link.edgeKind === 'mentions';
  ctx.save();
  ctx.strokeStyle = color;
  ctx.globalAlpha = alpha;
  ctx.lineWidth = screenLineWidth / scale;
  ctx.lineCap = 'round';
  if (dashed) {
    ctx.setLineDash([4.5 / scale, 3.5 / scale]);
  }
  ctx.beginPath();
  ctx.moveTo(src.x, src.y);
  if (link.curveOffset !== 0) {
    const dx = dst.x - src.x;
    const dy = dst.y - src.y;
    const dist = Math.hypot(dx, dy) || 1;
    const bend = link.curveOffset * Math.min(28, dist * 0.2);
    const mx = (src.x + dst.x) * 0.5 - (dy / dist) * bend;
    const my = (src.y + dst.y) * 0.5 + (dx / dist) * bend;
    ctx.quadraticCurveTo(mx, my, dst.x, dst.y);
  } else {
    ctx.lineTo(dst.x, dst.y);
  }
  ctx.stroke();
  ctx.restore();
}

function drawNode(
  ctx: CanvasRenderingContext2D,
  node: SimNode,
  palette: GraphPalette,
  scale: number,
  options: {
    alpha: number;
    isSelected: boolean;
    isHovered: boolean;
    isDragging: boolean;
    isSearchHit: boolean;
  },
) {
  const color = resolveNodeColor(node, palette);
  const { alpha, isSelected, isHovered, isDragging, isSearchHit } = options;
  const active = isSelected || isHovered || isDragging;

  ctx.save();
  ctx.globalAlpha = alpha;

  // Soft outer glow halo for active, dragged, or search-hit nodes
  if (active || isSearchHit) {
    ctx.save();
    ctx.fillStyle = isSelected || isSearchHit ? palette.accent : color;
    ctx.globalAlpha = isSelected ? 0.22 : 0.16;
    const haloR = node.radius + (isDragging ? 7.5 : 5.5) / Math.max(0.65, scale);
    if (node.nodeKind === 'entity') {
      traceDiamond(ctx, node.x, node.y, haloR);
    } else {
      ctx.beginPath();
      ctx.arc(node.x, node.y, haloR, 0, Math.PI * 2);
    }
    ctx.fill();
    ctx.restore();
  }

  // Subtle concentric insight aura for `observation` memories
  if (node.memoryKind === 'observation') {
    ctx.save();
    ctx.fillStyle = palette.insightColor;
    ctx.strokeStyle = palette.insightColor;
    ctx.globalAlpha = alpha * 0.2;
    ctx.beginPath();
    ctx.arc(node.x, node.y, node.radius + 4, 0, Math.PI * 2);
    ctx.fill();
    ctx.globalAlpha = alpha * 0.45;
    ctx.lineWidth = 1 / scale;
    ctx.stroke();
    ctx.restore();
  }

  // Main node body (circle for memory, rounded diamond for entity)
  ctx.fillStyle = color;
  ctx.strokeStyle = isSelected ? palette.accent : isHovered ? palette.inkPrimary : palette.floating;
  ctx.lineWidth = (active ? 2.2 : 1.5) / scale;

  if (node.nodeKind === 'entity') {
    traceDiamond(ctx, node.x, node.y, node.radius);
  } else {
    ctx.beginPath();
    ctx.arc(node.x, node.y, node.radius, 0, Math.PI * 2);
  }
  ctx.fill();
  ctx.stroke();
  ctx.restore();
}

interface LabelBox {
  x1: number;
  y1: number;
  x2: number;
  y2: number;
}

function boxesOverlap(a: LabelBox, b: LabelBox): boolean {
  return a.x1 < b.x2 && a.x2 > b.x1 && a.y1 < b.y2 && a.y2 > b.y1;
}

function drawScreenLabel(
  ctx: CanvasRenderingContext2D,
  node: SimNode,
  cam: GraphCamera,
  palette: GraphPalette,
  placed: LabelBox[],
  options: {
    prominent: boolean;
    pillBackdrop: boolean;
    forcePlace?: boolean;
  },
) {
  if (!node.label) return;
  const pt = worldToScreen(node.x, node.y, cam);
  const screenRadius = node.radius * cam.scale;
  const labelY = pt.y + screenRadius + 11;

  ctx.font = `${options.prominent ? 600 : 500} 11px ${palette.fontSans}`;
  const textW = ctx.measureText(node.label).width;
  const padX = options.pillBackdrop ? 6 : 3;
  const boxH = 16;
  const box: LabelBox = {
    x1: pt.x - textW * 0.5 - padX,
    y1: labelY - boxH * 0.5,
    x2: pt.x + textW * 0.5 + padX,
    y2: labelY + boxH * 0.5,
  };

  if (!options.forcePlace) {
    for (const prev of placed) {
      if (boxesOverlap(box, prev)) return;
    }
  }
  placed.push(box);

  ctx.save();
  ctx.textAlign = 'center';
  ctx.textBaseline = 'middle';
  if (options.pillBackdrop) {
    ctx.fillStyle = palette.floating;
    ctx.globalAlpha = 0.92;
    traceRoundedRect(ctx, box.x1, box.y1, box.x2 - box.x1, boxH, 8);
    ctx.fill();
  } else {
    // Crisp floating halo keeps overview text legible over crossing edges without visual clutter.
    ctx.strokeStyle = palette.floating;
    ctx.lineJoin = 'round';
    ctx.lineWidth = 3.2;
    ctx.globalAlpha = 0.88;
    ctx.strokeText(node.label, pt.x, labelY + 0.5);
  }
  ctx.fillStyle = options.prominent ? palette.inkPrimary : palette.inkSecondary;
  ctx.globalAlpha = options.prominent ? 0.96 : 0.88;
  ctx.fillText(node.label, pt.x, labelY + 0.5);
  ctx.restore();
}

/**
 * Renders the complete constellation in a single 60/120fps High-DPI Canvas 2D pass:
 * dot grid -> dimmed edges -> highlighted edges -> dimmed nodes -> highlighted nodes ->
 * screen-space AABB collision-culled Zoom-LOD labels.
 */
export function renderGraphCanvas(ctx: CanvasRenderingContext2D, state: GraphRenderState): void {
  const {
    sim,
    camera,
    palette,
    width,
    height,
    dpr,
    selectedId,
    hoveredId,
    draggingId,
    searchMatches,
  } = state;

  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, width, height);

  // 1. Subtle spatial grid in screen space
  drawSpatialDotGrid(ctx, camera, width, height, palette);

  // Determine focus subgraph (selection locks focus; hover highlights smoothly when idle).
  const focusId = selectedId ?? hoveredId;
  const focusNeighbors = focusId ? (sim.neighbors.get(focusId) ?? null) : null;
  const hasFilter = focusId !== null || searchMatches !== null;

  // Selection / hover always illuminates its full 1-hop neighborhood even when a locate filter is active.
  const isNodeHighlighted = (id: string): boolean => {
    if (focusId !== null) {
      return id === focusId || Boolean(focusNeighbors?.has(id)) || Boolean(searchMatches?.has(id));
    }
    if (searchMatches !== null) {
      return searchMatches.has(id);
    }
    return true;
  };

  const isLinkHighlighted = (link: SimLink): boolean => {
    if (focusId !== null) {
      return link.source === focusId || link.target === focusId;
    }
    if (searchMatches !== null) {
      return searchMatches.has(link.source) || searchMatches.has(link.target);
    }
    return true;
  };

  // 2. Enter world-space transform for edges and nodes
  ctx.save();
  ctx.translate(camera.x, camera.y);
  ctx.scale(camera.scale, camera.scale);

  // Edges pass A: dimmed background edges
  for (const link of sim.links) {
    if (hasFilter && isLinkHighlighted(link)) continue;
    const src = sim.nodeMap.get(link.source);
    const dst = sim.nodeMap.get(link.target);
    if (!src || !dst) continue;
    const baseAlpha = hasFilter ? 0.08 : link.edgeKind === 'mentions' ? 0.24 : 0.34;
    drawLink(ctx, link, src, dst, resolveLinkColor(link, palette), baseAlpha, 1.05, camera.scale);
  }

  // Edges pass B: highlighted focal edges on top
  if (hasFilter) {
    for (const link of sim.links) {
      if (!isLinkHighlighted(link)) continue;
      const src = sim.nodeMap.get(link.source);
      const dst = sim.nodeMap.get(link.target);
      if (!src || !dst) continue;
      drawLink(ctx, link, src, dst, resolveLinkColor(link, palette), 0.82, 1.75, camera.scale);
    }
  }

  // Nodes pass A: dimmed background nodes
  for (const node of sim.nodes) {
    if (hasFilter && isNodeHighlighted(node.id)) continue;
    const alpha = hasFilter ? 0.16 : node.historical ? 0.45 : 0.94;
    drawNode(ctx, node, palette, camera.scale, {
      alpha,
      isSelected: false,
      isHovered: false,
      isDragging: false,
      isSearchHit: false,
    });
  }

  // Nodes pass B: highlighted / focused / hovered / search-hit nodes on top
  if (hasFilter) {
    for (const node of sim.nodes) {
      if (!isNodeHighlighted(node.id)) continue;
      if (node.id === selectedId || node.id === hoveredId) continue;
      drawNode(ctx, node, palette, camera.scale, {
        alpha: node.historical ? 0.62 : 1,
        isSelected: false,
        isHovered: false,
        isDragging: draggingId === node.id,
        isSearchHit: Boolean(searchMatches?.has(node.id)),
      });
    }
  }

  // Always draw hovered & selected node last so they sit above every sibling
  for (const topId of [hoveredId, selectedId]) {
    if (!topId) continue;
    if (topId === hoveredId && hoveredId === selectedId) continue;
    const node = sim.nodeMap.get(topId);
    if (!node) continue;
    drawNode(ctx, node, palette, camera.scale, {
      alpha: 1,
      isSelected: topId === selectedId,
      isHovered: topId === hoveredId,
      isDragging: topId === draggingId,
      isSearchHit: Boolean(searchMatches?.has(topId)),
    });
  }

  ctx.restore();

  // 3. Screen-space collision-culled Zoom-LOD labels (razor-sharp 11px at every zoom)
  const placed: LabelBox[] = [];

  // Tier 1: selected & hovered nodes (always placed cleanly)
  for (const topId of [selectedId, hoveredId]) {
    if (!topId) continue;
    if (topId === hoveredId && hoveredId === selectedId) continue;
    const node = sim.nodeMap.get(topId);
    if (node) {
      drawScreenLabel(ctx, node, camera, palette, placed, {
        prominent: true,
        pillBackdrop: true,
        forcePlace: true,
      });
    }
  }

  // Tier 2: active search matches
  if (searchMatches) {
    for (const node of sim.labelOrder) {
      if (!searchMatches.has(node.id) || node.id === selectedId || node.id === hoveredId) continue;
      drawScreenLabel(ctx, node, camera, palette, placed, {
        prominent: true,
        pillBackdrop: true,
      });
    }
  }

  // Tier 3: direct 1-hop neighbors of focused node
  if (focusNeighbors) {
    for (const node of sim.labelOrder) {
      if (!focusNeighbors.has(node.id) || node.id === selectedId || node.id === hoveredId) continue;
      drawScreenLabel(ctx, node, camera, palette, placed, {
        prominent: false,
        pillBackdrop: true,
      });
    }
  }

  // Tier 4: calm overview labels with Zoom LOD + strict AABB non-overlap culling
  if (!hasFilter) {
    const maxLabels = camera.scale < 0.85 ? 16 : camera.scale < 1.25 ? 28 : sim.labelOrder.length;
    let shown = 0;
    for (const node of sim.labelOrder) {
      if (shown >= maxLabels) break;
      if (camera.scale < 0.85 && node.nodeKind !== 'entity' && node.degree < 3) continue;
      if (
        camera.scale < 1.2 &&
        node.nodeKind !== 'entity' &&
        node.degree < 2 &&
        sim.nodes.length > 20
      ) {
        continue;
      }
      const before = placed.length;
      drawScreenLabel(ctx, node, camera, palette, placed, {
        prominent: false,
        pillBackdrop: false,
      });
      if (placed.length > before) shown += 1;
    }
  }
}
