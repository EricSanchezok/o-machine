import {
  type EdgeKind,
  type EntitySummary,
  formatEntityKind,
  type MemoryGraphResponse,
  type MemoryKind,
  type MemoryRecord,
} from '@/features/extensions/views/memory/types';

export type GraphNodeKind = 'memory' | 'entity';

export interface SimNode {
  id: string;
  nodeKind: GraphNodeKind;
  label: string;
  sublabel: string;
  searchText: string;
  memoryKind?: MemoryKind;
  historical?: boolean;
  radius: number;
  degree: number;
  x: number;
  y: number;
  vx: number;
  vy: number;
  pinned?: boolean;
  memory?: MemoryRecord;
  entity?: EntitySummary;
}

export interface SimLink {
  id: string;
  source: string;
  target: string;
  edgeKind: EdgeKind | 'mentions';
  weight: number;
  /** Signed parallel offset index (`0` for single edge, `±0.5, ±1, ...` for multi-edges). */
  curveOffset: number;
}

export interface GraphBounds {
  minX: number;
  minY: number;
  maxX: number;
  maxY: number;
  width: number;
  height: number;
  centerX: number;
  centerY: number;
}

export interface GraphSimulation {
  nodes: SimNode[];
  links: SimLink[];
  nodeMap: Map<string, SimNode>;
  neighbors: Map<string, Set<string>>;
  incidentLinks: Map<string, SimLink[]>;
  /** Nodes sorted descending by degree/priority for stable LOD label placement. */
  labelOrder: SimNode[];
}

const GOLDEN_ANGLE = Math.PI * (3 - Math.sqrt(5));

const LEADING_DATE_PREFIX_RE =
  /^(?:(?:on|as\s+of|since|by|from|around|during|after|before|in)\s+)?(?:the\s+)?\d{4}[-/.年]\d{1,2}(?:[-/.月]\d{1,2}日?)?(?:\s*\([^)]*\))?[\s,，:：—–-]*/i;
const LEADING_ACTOR_PREFIX_RE = /^(?:the\s+user|user|the\s+assistant|assistant)\s+/i;

function hashString(input: string): number {
  let h = 2166136261;
  for (let i = 0; i < input.length; i += 1) {
    h ^= input.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

function truncateVisual(text: string, maxUnits: number): string {
  const clean = text.replace(/\s+/g, ' ').trim();
  if (!clean) return '';
  let units = 0;
  let cut = 0;
  for (const ch of clean) {
    const code = ch.codePointAt(0) ?? 0;
    const w = code > 0x2e80 ? 2 : 1;
    if (units + w > maxUnits) {
      return `${clean.slice(0, cut).replace(/[\s,，:：;；.-]+$/, '')}…`;
    }
    units += w;
    cut += ch.length;
  }
  return clean;
}

/**
 * Strips repetitive date stamps (`On 2026-12-10, ...`, `As of 2026-12-10 ...`) and generic
 * boilerplate lead-ins so constellation labels stay informative at a glance.
 */
function formatMemoryNodeLabel(content: string): string {
  let text = content.replace(/\s+/g, ' ').trim();
  const withoutDate = text.replace(LEADING_DATE_PREFIX_RE, '').trim();
  if (withoutDate.length >= 6) {
    text = withoutDate;
  }
  const withoutActor = text.replace(LEADING_ACTOR_PREFIX_RE, '').trim();
  if (withoutActor.length >= 8) {
    text = withoutActor;
  }
  return truncateVisual(text, 20);
}

/**
 * Builds an open-world, pre-settled force-directed constellation centered around `(0, 0)`.
 *
 * No invisible canvas walls clamp node coordinates: the constellation breathes freely at any
 * node count (`5..120+`) and exposes exact bounding boxes (`computeGraphBounds`) for automatic
 * Fit-to-View camera placement plus O(1) neighbor lookup.
 */
export function buildGraphSimulation(
  snapshot: MemoryGraphResponse,
  options: {
    activeEdgeKinds: ReadonlySet<EdgeKind>;
    includeEntities: boolean;
  },
): GraphSimulation {
  const { activeEdgeKinds, includeEntities } = options;

  const nodes: SimNode[] = [];
  const nodeMap = new Map<string, SimNode>();
  const rawLinks: Omit<SimLink, 'curveOffset'>[] = [];
  const degreeMap = new Map<string, number>();

  const bumpDegree = (id: string) => {
    degreeMap.set(id, (degreeMap.get(id) ?? 0) + 1);
  };

  for (const edge of snapshot.edges) {
    if (!activeEdgeKinds.has(edge.edge_kind)) continue;
    rawLinks.push({
      id: `${edge.src_id}->${edge.dst_id}:${edge.edge_kind}`,
      source: edge.src_id,
      target: edge.dst_id,
      edgeKind: edge.edge_kind,
      weight: Math.max(0.2, Math.min(1, edge.weight || 0.5)),
    });
    bumpDegree(edge.src_id);
    bumpDegree(edge.dst_id);
  }

  const visibleEntityIds = new Set<string>();
  if (includeEntities) {
    for (const link of snapshot.memory_entities) {
      visibleEntityIds.add(link.entity_id);
    }
    for (const link of snapshot.memory_entities) {
      const entityNodeId = `entity:${link.entity_id}`;
      rawLinks.push({
        id: `${link.memory_id}->${entityNodeId}`,
        source: link.memory_id,
        target: entityNodeId,
        edgeKind: 'mentions',
        weight: 0.45,
      });
      bumpDegree(link.memory_id);
      bumpDegree(entityNodeId);
    }
  }

  const totalCount = snapshot.nodes.length + (includeEntities ? visibleEntityIds.size : 0);
  // Open-world landscape-proportioned spiral (`1.35:1`) matching wide desktop Panel viewports.
  const baseSpread = Math.max(170, Math.sqrt(Math.max(1, totalCount)) * 54);

  snapshot.nodes.forEach((mem, idx) => {
    const deg = degreeMap.get(mem.id) ?? 0;
    const angle = idx * GOLDEN_ANGLE + ((hashString(mem.id) % 360) * Math.PI) / 1800;
    const r = Math.sqrt((idx + 1) / Math.max(1, totalCount)) * baseSpread;
    const node: SimNode = {
      id: mem.id,
      nodeKind: 'memory',
      label: formatMemoryNodeLabel(mem.content),
      sublabel: mem.bank,
      searchText: `${mem.content} ${mem.bank} ${mem.tags.join(' ')}`.toLowerCase(),
      memoryKind: mem.kind,
      historical: Boolean(mem.valid_to_ms),
      radius: Math.min(13.5, 6.5 + Math.sqrt(deg + mem.access_count * 0.35) * 1.35),
      degree: deg,
      x: Math.cos(angle) * r * 1.35,
      y: Math.sin(angle) * r * 0.92,
      vx: 0,
      vy: 0,
      memory: mem,
    };
    nodes.push(node);
    nodeMap.set(node.id, node);
  });

  if (includeEntities) {
    let eIdx = 0;
    for (const ent of snapshot.entities) {
      if (!visibleEntityIds.has(ent.id)) continue;
      const entityNodeId = `entity:${ent.id}`;
      const deg = degreeMap.get(entityNodeId) ?? 0;
      const angle = (snapshot.nodes.length + eIdx) * GOLDEN_ANGLE;
      const r = Math.sqrt((eIdx + 0.5) / Math.max(1, visibleEntityIds.size)) * (baseSpread * 0.72);
      const kindLabel = formatEntityKind(ent.kind);
      const node: SimNode = {
        id: entityNodeId,
        nodeKind: 'entity',
        label: truncateVisual(ent.canonical_name, 22),
        sublabel: kindLabel,
        searchText:
          `${ent.canonical_name} ${ent.kind} ${kindLabel} ${ent.aliases.join(' ')}`.toLowerCase(),
        radius: Math.min(12.5, 6.5 + Math.sqrt(deg + ent.mention_count * 0.3) * 1.25),
        degree: deg,
        x: Math.cos(angle) * r * 1.35,
        y: Math.sin(angle) * r * 0.92,
        vx: 0,
        vy: 0,
        entity: ent,
      };
      nodes.push(node);
      nodeMap.set(node.id, node);
      eIdx += 1;
    }
  }

  // Filter valid links and assign gentle symmetric curve offsets for parallel edges.
  const pairGroups = new Map<string, Omit<SimLink, 'curveOffset'>[]>();
  for (const link of rawLinks) {
    if (!nodeMap.has(link.source) || !nodeMap.has(link.target) || link.source === link.target) {
      continue;
    }
    const pairKey =
      link.source < link.target ? `${link.source}|${link.target}` : `${link.target}|${link.source}`;
    const bucket = pairGroups.get(pairKey);
    if (bucket) {
      bucket.push(link);
    } else {
      pairGroups.set(pairKey, [link]);
    }
  }

  const links: SimLink[] = [];
  const neighbors = new Map<string, Set<string>>();
  const incidentLinks = new Map<string, SimLink[]>();

  for (const node of nodes) {
    neighbors.set(node.id, new Set());
    incidentLinks.set(node.id, []);
  }

  for (const group of pairGroups.values()) {
    const count = group.length;
    group.forEach((raw, idx) => {
      const offset = count === 1 ? 0 : idx - (count - 1) / 2;
      const link: SimLink = { ...raw, curveOffset: offset };
      links.push(link);
      neighbors.get(link.source)?.add(link.target);
      neighbors.get(link.target)?.add(link.source);
      incidentLinks.get(link.source)?.push(link);
      incidentLinks.get(link.target)?.push(link);
    });
  }

  const labelOrder = nodes.slice().sort((a, b) => {
    const scoreA = a.degree * 2 + (a.nodeKind === 'entity' ? 3 : 0);
    const scoreB = b.degree * 2 + (b.nodeKind === 'entity' ? 3 : 0);
    return scoreB - scoreA;
  });

  const sim: GraphSimulation = {
    nodes,
    links,
    nodeMap,
    neighbors,
    incidentLinks,
    labelOrder,
  };

  // Pre-settle synchronously (<6 ms for <=120 nodes) so the constellation opens calm and spacious.
  for (let i = 0; i < 130; i += 1) {
    const alpha = Math.max(0.05, 1 - i / 138);
    stepSimulation(sim, { alpha, liveDrag: false });
  }

  // Re-center centroid cleanly to `(0, 0)` and zero residual velocities.
  if (nodes.length > 0) {
    let sumX = 0;
    let sumY = 0;
    for (const node of nodes) {
      sumX += node.x;
      sumY += node.y;
    }
    const meanX = sumX / nodes.length;
    const meanY = sumY / nodes.length;
    for (const node of nodes) {
      node.x -= meanX;
      node.y -= meanY;
      node.vx = 0;
      node.vy = 0;
    }
  }

  return sim;
}

/**
 * Advances the open-world damped force simulation by one tick and returns average squared speed.
 *
 * When `liveDrag` is true (user actively dragging a pinned node), spring stiffness stays gentle
 * and damping stays smooth so neighbors stretch organically without jittering or snapping back.
 */
export function stepSimulation(
  sim: GraphSimulation,
  options?: { alpha?: number; liveDrag?: boolean },
): number {
  const alpha = options?.alpha ?? 0.28;
  const liveDrag = options?.liveDrag ?? false;
  const { nodes, links, nodeMap } = sim;
  const n = nodes.length;
  if (n === 0) return 0;

  // Open-world repulsion scales UP gently with node count so 50–120 nodes never crush together.
  const repulsion = 4600 + Math.min(n, 120) * 38;
  const idealLinkLen = n > 60 ? 128 : 114;
  const minPadding = n > 60 ? 30 : 36;

  // Pairwise Coulomb repulsion + soft collision spacing
  for (let i = 0; i < n; i += 1) {
    const a = nodes[i];
    if (!a) continue;
    for (let j = i + 1; j < n; j += 1) {
      const b = nodes[j];
      if (!b) continue;
      const dx = b.x - a.x || 0.01;
      const dy = b.y - a.y || 0.01;
      const distSq = dx * dx + dy * dy;
      const dist = Math.sqrt(distSq);
      const minGap = a.radius + b.radius + minPadding;
      let force = repulsion / Math.max(distSq, 160);
      if (dist < minGap) {
        force += (minGap - dist) * 0.58;
      }
      const fx = (dx / dist) * force * alpha;
      const fy = (dy / dist) * force * alpha;
      if (!a.pinned) {
        a.vx -= fx;
        a.vy -= fy;
      }
      if (!b.pinned) {
        b.vx += fx;
        b.vy += fy;
      }
    }
  }

  // Spring attraction along edges
  const springK = liveDrag ? 0.056 : 0.046;
  for (const link of links) {
    const src = nodeMap.get(link.source);
    const dst = nodeMap.get(link.target);
    if (!src || !dst) continue;
    const dx = dst.x - src.x;
    const dy = dst.y - src.y;
    const dist = Math.sqrt(dx * dx + dy * dy) || 0.01;
    const targetLen = link.edgeKind === 'mentions' ? idealLinkLen * 0.78 : idealLinkLen;
    const stretch = (dist - targetLen) * springK * (0.62 + link.weight * 0.55) * alpha;
    const fx = (dx / dist) * stretch;
    const fy = (dy / dist) * stretch;
    if (!src.pinned) {
      src.vx += fx;
      src.vy += fy;
    }
    if (!dst.pinned) {
      dst.vx -= fx;
      dst.vy -= fy;
    }
  }

  // Gentle landscape-biased centering pull so the constellation fills wide viewports naturally.
  const gravityX = liveDrag ? 0.003 : 0.008;
  const gravityY = liveDrag ? 0.005 : 0.015;
  const damping = liveDrag ? 0.74 : 0.78;
  const maxStep = liveDrag ? 14 : 22;

  let totalSpeedSq = 0;
  for (const node of nodes) {
    if (node.pinned) {
      node.vx = 0;
      node.vy = 0;
      continue;
    }
    node.vx -= node.x * gravityX * alpha;
    node.vy -= node.y * gravityY * alpha;
    node.vx *= damping;
    node.vy *= damping;

    const speedSq = node.vx * node.vx + node.vy * node.vy;
    if (speedSq > maxStep * maxStep) {
      const speed = Math.sqrt(speedSq);
      node.vx = (node.vx / speed) * maxStep;
      node.vy = (node.vy / speed) * maxStep;
    }

    node.x += node.vx;
    node.y += node.vy;
    totalSpeedSq += node.vx * node.vx + node.vy * node.vy;
  }

  return totalSpeedSq / n;
}

/** Computes the exact world-space bounding box enclosing all nodes and their radii. */
export function computeGraphBounds(sim: GraphSimulation): GraphBounds {
  if (sim.nodes.length === 0) {
    return {
      minX: -120,
      minY: -120,
      maxX: 120,
      maxY: 120,
      width: 240,
      height: 240,
      centerX: 0,
      centerY: 0,
    };
  }
  let minX = Number.POSITIVE_INFINITY;
  let minY = Number.POSITIVE_INFINITY;
  let maxX = Number.NEGATIVE_INFINITY;
  let maxY = Number.NEGATIVE_INFINITY;

  for (const node of sim.nodes) {
    const pad = node.radius + 24;
    if (node.x - pad < minX) minX = node.x - pad;
    if (node.y - pad < minY) minY = node.y - pad;
    if (node.x + pad > maxX) maxX = node.x + pad;
    if (node.y + pad > maxY) maxY = node.y + pad;
  }

  const width = Math.max(120, maxX - minX);
  const height = Math.max(120, maxY - minY);
  return {
    minX,
    minY,
    maxX,
    maxY,
    width,
    height,
    centerX: (minX + maxX) * 0.5,
    centerY: (minY + maxY) * 0.5,
  };
}
