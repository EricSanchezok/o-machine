// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { AnswerPath } from './contract';
import type { Drawing, DrawingColor, DrawingShape, Point } from './drawing';
import { shapeOutline } from './outline';

export type Figure = Drawing | { type: 'Diagram'; paths: AnswerPath[] };
export type Part = { id: string; label: string; note?: string };
type MarkBase = { part?: string; color: DrawingColor; opacity: number };
type TextMark = MarkBase & {
  kind: 'text';
  x: number;
  y: number;
  size: number;
  text: string;
  anchor: 'start' | 'middle' | 'end';
  rotation: number;
  halo: number;
};
type PathMark = MarkBase & {
  kind: 'path';
  path: string;
  fill: DrawingColor;
  fillOpacity: number;
  weight: number;
  dashed: boolean;
};
export type FigureMark = TextMark | PathMark;
type HitRegion = { id: string; points: Point[]; filled: boolean };
export type FigureGeometry = {
  width: number;
  height: number;
  description: string;
  marks: FigureMark[];
  parts: Part[];
  regions: HitRegion[];
};

const degrees = Math.PI / 180;
const origin: Point = [0, 0];

// A conservative shared advance keeps both native fonts clear of the edge.
function captionWidth(text: string, size: number) {
  return Array.from(text).reduce(
    (sum, char) =>
      sum + (char.charCodeAt(0) >= 0x2e80 ? 1.05 : /[MW@%]/.test(char) ? 0.96 : 0.64) * size,
    0,
  );
}

// The dimension owns its caption. Prefer the outer side of a gently sloping
// line. Keep steep measurements horizontal and flip them inward at the edge.
function dimensionCaption(
  from: Point,
  to: Point,
  text: string,
  scale: number,
  width: number,
  height: number,
) {
  const x = (from[0] + to[0]) / 2;
  const y = (from[1] + to[1]) / 2;
  const dx = to[0] - from[0];
  const dy = to[1] - from[1];
  const size = 12 * scale;
  const length = captionWidth(text, size);
  if (Math.abs(dy) > Math.abs(dx)) {
    const right = x + 12 * scale + length <= width || x < width / 2;
    return {
      x: x + (right ? 9 : -9) * scale,
      y: y + 4 * scale,
      anchor: right ? ('start' as const) : ('end' as const),
      size,
      rotation: 0,
      text,
    };
  }
  const angle = dx ? Math.atan(dy / dx) : 0;
  const below =
    y > height / 2 && y + 20 * scale + (Math.abs(Math.sin(angle)) * length) / 2 <= height;
  const offset = (below ? 16 : -8) * scale;
  return {
    x: x - Math.sin(angle) * offset,
    y: y + Math.cos(angle) * offset,
    anchor: 'middle' as const,
    size,
    rotation: angle / degrees,
    text,
  };
}

// Flatten groups once for both painters. The same world coordinates drive
// hit testing, including when a small part rotates inside a translated group.
function frame(offset: Point, angle: number, scale: number) {
  const c = Math.cos(angle * degrees) * scale;
  const s = Math.sin(angle * degrees) * scale;
  const place = ([x, y]: Point): Point => [offset[0] + x * c - y * s, offset[1] + x * s + y * c];
  return { place, angle, scale };
}

export function figureGeometry(figure: Figure): FigureGeometry {
  if (figure.type === 'Diagram') return legacyPaths(figure.paths);
  const { width, height, shapes } = figure.scene;
  const parts = new Map<string, Part>();
  const regions: HitRegion[] = [];
  const marks: FigureMark[] = [];
  function caption(mark: Omit<TextMark, 'kind' | 'halo'>) {
    const { part, text, size, anchor, rotation } = mark;
    if (!mark.opacity || mark.color === 'none') return;
    const length = captionWidth(text, size);
    const start = anchor === 'end' ? -length : anchor === 'middle' ? -length / 2 : 0;
    const c = Math.cos(rotation * degrees);
    const s = Math.sin(rotation * degrees);
    const center = start + length / 2;
    // Keep on-canvas anchors legible. Off-canvas objects may deliberately
    // move out of view. The tap segment follows the adjusted baseline.
    const fit = (position: number, extent: number, bound: number) =>
      extent * 2 > bound ? bound / 2 : Math.max(extent, Math.min(position, bound - extent));
    let { x, y } = mark;
    if (x >= 0 && x <= width && y >= 0 && y <= height) {
      const cx = x + c * center + (s * size) / 3;
      const cy = y + s * center - (c * size) / 3;
      x += fit(cx, (Math.abs(c) * length) / 2 + Math.abs(s) * size * 0.7 + 2, width) - cx;
      y += fit(cy, (Math.abs(s) * length) / 2 + Math.abs(c) * size * 0.7 + 2, height) - cy;
    }
    marks.push({ ...mark, x, y, kind: 'text', halo: mark.color === 'paper' ? 0 : size * 0.17 });
    if (!part) return;
    const { place } = frame([x, y], rotation, 1);
    regions.push({
      id: part,
      points: [place([start, -size / 3]), place([start + length, -size / 3])],
      filled: false,
    });
  }

  function paint(items: DrawingShape[], transform: ReturnType<typeof frame>, parent?: string) {
    const { place, angle, scale } = transform;
    for (const shape of items) {
      const part = shape.label ?? parent;
      if (shape.label && (!parts.has(shape.label) || shape.note)) {
        parts.set(shape.label, { id: shape.label, label: shape.label, note: shape.note });
      }
      if (shape.type === 'group') {
        const child = frame(
          place(shape.translate ?? origin),
          angle + (shape.rotate ?? 0),
          scale * (shape.scale ?? 1),
        );
        paint(shape.shapes, child, part);
        continue;
      }
      if (shape.type === 'text') {
        const [x, y] = place([shape.x, shape.y]);
        const size = (shape.size ?? 13) * scale;
        caption({
          x,
          y,
          text: shape.text,
          color: shape.color ?? 'ink',
          opacity: 1,
          anchor: shape.anchor ?? 'middle',
          size,
          rotation: angle,
          part,
        });
        continue;
      }
      const color = shape.color ?? (shape.type === 'dimension' ? 'muted' : 'ink');
      const fill = shape.fill ?? 'none';
      const weight = (shape.strokeWidth ?? (shape.type === 'dimension' ? 1 : 2)) * scale;
      const opacity = shape.opacity ?? 1;
      const outline = shapeOutline(shape, transform);
      marks.push({
        kind: 'path',
        path: outline.path,
        color,
        fill,
        weight,
        opacity,
        dashed: shape.dashed ?? false,
        fillOpacity: 1,
        part,
      });
      if (part && opacity > 0 && (fill !== 'none' || (color !== 'none' && weight > 0)))
        regions.push({ id: part, points: outline.points, filled: fill !== 'none' });
      if (outline.arrowHead && color !== 'none' && weight > 0) {
        marks.push({
          kind: 'path',
          path: outline.arrowHead,
          color: 'none',
          fill: color,
          weight: 0,
          opacity,
          dashed: false,
          fillOpacity: 1,
          part,
        });
      }
      if (shape.type === 'dimension') {
        caption({
          color,
          opacity,
          part,
          ...dimensionCaption(place(shape.from), place(shape.to), shape.text, scale, width, height),
        });
      }
    }
  }
  paint(shapes, frame(origin, 0, 1));
  return { width, height, marks, regions, parts: [...parts.values()], description: figure.label };
}

// V1 paths have independent labels and a fixed 100 × 100 coordinate space.
// Clip only empty margins in a shared band, never stretch individual paths.
function legacyPaths(paths: AnswerPath[]): FigureGeometry {
  const top =
    paths.length > 1
      ? [25, 0, 50].find((start) =>
          paths.every((path) => path.points.every(([, y]) => y >= start && y <= start + 50)),
        )
      : undefined;
  const parts: Part[] = [];
  const regions: HitRegion[] = [];
  const colors = ['teal', 'orange', 'blue', 'violet', 'muted'] as const;
  const marks = paths.map(({ points, label }, index): PathMark => {
    const part = `${index}/${label}`;
    parts.push({ id: part, label });
    const shifted = points.map(([x, y]): Point => [x + 2, y - (top ?? 0) + 2]);
    const first = shifted[0],
      last = shifted[shifted.length - 1];
    const closed =
      shifted.length > 2 &&
      first !== undefined &&
      last !== undefined &&
      first[0] === last[0] &&
      first[1] === last[1];
    regions.push({ id: part, points: shifted, filled: closed });
    const color = colors[index % colors.length] ?? 'muted';
    return {
      kind: 'path',
      path: `M${shifted.join(' L')}`,
      color,
      fill: closed ? color : 'none',
      weight: index === 0 ? 1.15 : 0.86,
      opacity: 1,
      fillOpacity: 0.12,
      dashed: false,
      part,
    };
  });
  return {
    width: 104,
    height: top === undefined ? 104 : 54,
    parts,
    regions,
    marks,
    description: parts.map((part) => part.label).join(' · '),
  };
}

export function partOpacity(mark: FigureMark, selection?: string) {
  return selection && mark.part && mark.part !== selection && mark.kind !== 'text'
    ? mark.opacity * 0.36
    : mark.opacity;
}

// Invert the native 'meet' scaling including letterboxing. Select the closest
// stroke within the touch radius, breaking ties by the visible paint order.
export function partAt(
  figure: FigureGeometry,
  x: number,
  y: number,
  width: number,
  height: number,
  radius = 22,
) {
  const scale = Math.min(width / figure.width, height / figure.height);
  if (!(scale > 0)) return;
  const px = (x - width / 2) / scale + figure.width / 2;
  const py = (y - height / 2) / scale + figure.height / 2;
  let nearest = radius / scale;
  let selection: string | undefined;
  for (const { id, points, filled } of figure.regions) {
    let inside = false;
    let previous = filled ? points.at(-1) : points[0];
    if (!previous) continue;
    for (const current of points) {
      const [ax, ay]: Point = previous;
      const [bx, by] = current;
      const dx = bx - ax,
        dy = by - ay;
      if (filled && ay > py !== by > py && px < ax + ((py - ay) * dx) / dy) inside = !inside;
      const t = Math.max(
        0,
        Math.min(1, ((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy || 1)),
      );
      const distance = Math.hypot(px - ax - t * dx, py - ay - t * dy);
      if (distance <= nearest) {
        nearest = distance;
        selection = id;
      }
      previous = current;
    }
    if (inside) {
      nearest = 0;
      selection = id;
    }
  }
  return selection;
}
