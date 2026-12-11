import type {
  EdgeKind,
  EntitySummary,
  MemoryGraphResponse,
  MemoryKind,
  MemoryRecord,
} from '@/features/extensions/views/memory/types';

export type GraphNodeKind = 'memory' | 'entity';

export interface SimNode {
  id: string;
  nodeKind: GraphNodeKind;
  label: string;
  sublabel: string;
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
}

export interface GraphSimulation {
  nodes: SimNode[];
  links: SimLink[];
  nodeMap: Map<string, SimNode>;
}

const GOLDEN_ANGLE = Math.PI * (3 - Math.sqrt(5));

function hashString(input: string): number {
  let h = 2166136261;
  for (let i = 0; i < input.length; i += 1) {
    h ^= input.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

function truncateLabel(text: string, maxLen: number): string {
  const singleLine = text.replace(/\s+/g, ' ').trim();
  if (singleLine.length <= maxLen) return singleLine;
  return `${singleLine.slice(0, maxLen - 1)}…`;
}

/**
 * Builds a deterministic, pre-settled force-directed layout from a `memory.graph` snapshot.
 * Runs 90 synchronous iterations upfront (<5 ms for <=120 nodes) so the canvas opens settled
 * without chaotic explosion, and exposes `stepSimulation` for gentle post-drag relaxation.
 */
export function buildGraphSimulation(
  snapshot: MemoryGraphResponse,
  options: {
    activeEdgeKinds: ReadonlySet<EdgeKind>;
    includeEntities: boolean;
    width: number;
    height: number;
  },
): GraphSimulation {
  const { activeEdgeKinds, includeEntities, width, height } = options;
  const cx = width / 2;
  const cy = height / 2;

  const nodes: SimNode[] = [];
  const nodeMap = new Map<string, SimNode>();
  const links: SimLink[] = [];
  const degreeMap = new Map<string, number>();

  const bumpDegree = (id: string) => {
    degreeMap.set(id, (degreeMap.get(id) ?? 0) + 1);
  };

  for (const edge of snapshot.edges) {
    if (!activeEdgeKinds.has(edge.edge_kind)) continue;
    links.push({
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
      links.push({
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
  const spread = Math.min(width, height) * (totalCount > 40 ? 0.42 : 0.38);

  snapshot.nodes.forEach((mem, idx) => {
    const deg = degreeMap.get(mem.id) ?? 0;
    const angle = idx * GOLDEN_ANGLE + ((hashString(mem.id) % 360) * Math.PI) / 1800;
    const r = Math.sqrt((idx + 1) / Math.max(1, totalCount)) * spread;
    const node: SimNode = {
      id: mem.id,
      nodeKind: 'memory',
      label: truncateLabel(mem.content, 11),
      sublabel: mem.bank,
      memoryKind: mem.kind,
      historical: Boolean(mem.valid_to_ms),
      radius: Math.min(13, 6.5 + Math.sqrt(deg + mem.access_count * 0.4) * 1.45),
      degree: deg,
      x: cx + Math.cos(angle) * r,
      y: cy + Math.sin(angle) * r,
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
      const r = Math.sqrt((eIdx + 0.5) / Math.max(1, visibleEntityIds.size)) * (spread * 0.72);
      const node: SimNode = {
        id: entityNodeId,
        nodeKind: 'entity',
        label: ent.canonical_name,
        sublabel: ent.kind,
        radius: Math.min(12, 6 + Math.sqrt(deg + ent.mention_count * 0.3) * 1.25),
        degree: deg,
        x: cx + Math.cos(angle) * r,
        y: cy + Math.sin(angle) * r,
        vx: 0,
        vy: 0,
        entity: ent,
      };
      nodes.push(node);
      nodeMap.set(node.id, node);
      eIdx += 1;
    }
  }

  const validLinks = links.filter((l) => nodeMap.has(l.source) && nodeMap.has(l.target));
  const sim: GraphSimulation = { nodes, links: validLinks, nodeMap };

  for (let i = 0; i < 90; i += 1) {
    const alpha = Math.max(0.06, 1 - i / 96);
    stepSimulation(sim, width, height, alpha);
  }
  for (const node of sim.nodes) {
    node.vx = 0;
    node.vy = 0;
  }

  return sim;
}

/**
 * Advances the damped force-directed layout by one tick and returns total kinetic energy so
 * callers can stop `requestAnimationFrame` as soon as the graph settles.
 */
export function stepSimulation(
  sim: GraphSimulation,
  width: number,
  height: number,
  alpha = 0.35,
): number {
  const { nodes, links, nodeMap } = sim;
  const cx = width / 2;
  const cy = height / 2;
  const n = nodes.length;
  if (n === 0) return 0;

  const repulsion = n > 50 ? 2200 : 5200;
  const idealLinkLen = n > 50 ? 82 : 122;

  // Pairwise Coulomb repulsion + gentle collision padding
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
      const minGap = a.radius + b.radius + (n > 40 ? 24 : 44);
      let force = repulsion / Math.max(distSq, 120);
      if (dist < minGap) {
        force += (minGap - dist) * 0.55;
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
  for (const link of links) {
    const src = nodeMap.get(link.source);
    const dst = nodeMap.get(link.target);
    if (!src || !dst) continue;
    const dx = dst.x - src.x;
    const dy = dst.y - src.y;
    const dist = Math.sqrt(dx * dx + dy * dy) || 0.01;
    const targetLen = link.edgeKind === 'mentions' ? idealLinkLen * 0.8 : idealLinkLen;
    const stretch = (dist - targetLen) * 0.048 * (0.6 + link.weight * 0.6) * alpha;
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

  // Center gravity + velocity damping
  let energy = 0;
  const pad = 28;
  for (const node of nodes) {
    if (node.pinned) {
      node.vx = 0;
      node.vy = 0;
      continue;
    }
    node.vx += (cx - node.x) * 0.008 * alpha;
    node.vy += (cy - node.y) * 0.008 * alpha;
    node.vx *= 0.8;
    node.vy *= 0.8;

    const maxStep = 18;
    const speed = Math.sqrt(node.vx * node.vx + node.vy * node.vy);
    if (speed > maxStep) {
      node.vx = (node.vx / speed) * maxStep;
      node.vy = (node.vy / speed) * maxStep;
    }

    node.x = Math.max(pad, Math.min(width - pad, node.x + node.vx));
    node.y = Math.max(pad, Math.min(height - pad, node.y + node.vy));
    energy += node.vx * node.vx + node.vy * node.vy;
  }

  return energy;
}
