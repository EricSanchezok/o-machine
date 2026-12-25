// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

import type { DrawingShape, Point } from './drawing';

type Geometry = Exclude<DrawingShape, { type: 'text' | 'group' }>;
type Transform = { place: (p: Point) => Point; angle: number; scale: number };
type Outline = {
  path: string;
  points: Point[];
  arrowHead?: string;
};

function arrowHead(tail: Point, tip: Point, size: number) {
  const dx = tip[0] - tail[0],
    dy = tip[1] - tail[1];
  const length = Math.hypot(dx, dy);
  if (length < 0.001) return;
  const x = (dx * size) / length,
    y = (dy * size) / length;
  const a = tip[0] - x,
    b = tip[1] - y;
  return `M${tip} L${a - y * 0.42},${b + x * 0.42} L${a + y * 0.42},${b - x * 0.42} Z`;
}

function dimension(from: Point, to: Point, scale: number): Outline {
  const dx = to[0] - from[0],
    dy = to[1] - from[1];
  const length = Math.hypot(dx, dy) || 1;
  const nx = (-dy * 4 * scale) / length,
    ny = (dx * 4 * scale) / length;
  const tick = ([x, y]: Point) => `M${x - nx},${y - ny} L${x + nx},${y + ny}`;
  return {
    path: `M${from} L${to} ${tick(from)} ${tick(to)}`,
    points: [from, to],
  };
}

// Use exact SVG primitives for painting. Samples are only for nearby taps.
function bezierSamples(points: Point[]) {
  const [a, b, c, d] = points;
  if (!a || !b || !c) return points;
  return Array.from({ length: 25 }, (_, i): Point => {
    const t = i / 24,
      u = 1 - t;
    const coordinate = (k: 0 | 1) =>
      d
        ? u * u * u * a[k] + 3 * u * u * t * b[k] + 3 * u * t * t * c[k] + t * t * t * d[k]
        : u * u * a[k] + 2 * u * t * b[k] + t * t * c[k];
    return [coordinate(0), coordinate(1)];
  });
}

function oval(
  shape: Extract<Geometry, { type: 'circle' | 'ellipse' | 'arc' }>,
  transform: Transform,
): Outline {
  const { place, angle, scale } = transform;
  const rx = shape.type === 'ellipse' ? shape.rx : shape.r;
  const ry = shape.type === 'ellipse' ? shape.ry : shape.r;
  const start = shape.type === 'arc' ? shape.start : 0;
  const sweep = shape.type === 'arc' ? Math.max(-360, Math.min(360, shape.end - start)) : 360;
  const point = (t: number) => {
    const theta = ((start + t * sweep) * Math.PI) / 180;
    return place([shape.cx + rx * Math.cos(theta), shape.cy + ry * Math.sin(theta)]);
  };
  const arc = `A${rx * scale},${ry * scale} ${angle} 0 ${sweep >= 0 ? 1 : 0} `;
  const path = `M${point(0)} ${arc}${point(0.5)} ${arc}${point(1)}${shape.type === 'arc' ? '' : ' Z'}`;
  const points = Array.from({ length: 41 }, (_, i) => point(i / 40));
  const head =
    shape.type === 'arc' && shape.arrow ? arrowHead(point(0.98), point(1), 9 * scale) : undefined;
  return { path, points, arrowHead: head };
}

function rectangle(shape: Extract<Geometry, { type: 'rect' }>, { place }: Transform): Outline {
  const { x, y, width, height } = shape;
  const right = x + width,
    bottom = y + height;
  const r = Math.min(shape.radius ?? 0, width / 2, height / 2);
  const a = place([x, y]),
    b = place([right, y]),
    c = place([right, bottom]),
    d = place([x, bottom]);
  const points = [a, b, c, d, a];
  if (!r) return { path: `M${points.join(' L')} Z`, points };
  return {
    points,
    path: [
      `M${place([x + r, y])} L${place([right - r, y])} Q${b} ${place([right, y + r])}`,
      `L${place([right, bottom - r])} Q${c} ${place([right - r, bottom])}`,
      `L${place([x + r, bottom])} Q${d} ${place([x, bottom - r])}`,
      `L${place([x, y + r])} Q${a} ${place([x + r, y])} Z`,
    ].join(' '),
  };
}

export function shapeOutline(shape: Geometry, transform: Transform): Outline {
  const { place, scale } = transform;
  switch (shape.type) {
    case 'arc':
    case 'ellipse':
    case 'circle':
      return oval(shape, transform);
    case 'rect':
      return rectangle(shape, transform);
    case 'dimension':
      return dimension(place(shape.from), place(shape.to), scale);
    case 'line':
    case 'arrow': {
      const a = place(shape.from),
        b = place(shape.to);
      const size = Math.min(
        Math.hypot(b[0] - a[0], b[1] - a[1]) * 0.55,
        (7 + (shape.strokeWidth ?? 2)) * scale,
      );
      return {
        path: `M${a} L${b}`,
        points: [a, b],
        arrowHead: shape.type === 'arrow' ? arrowHead(a, b, size) : undefined,
      };
    }
    default: {
      const points = shape.points.map(place);
      const closed = shape.type === 'polygon';
      const curve = shape.type === 'curve';
      const first = points[0],
        tail = points.at(-2),
        end = points.at(-1);
      if (!first || !tail || !end) return { path: '', points };
      const head = !closed && shape.arrow ? arrowHead(tail, end, 9 * scale) : undefined;
      const path = curve
        ? `M${first} ${points.length === 3 ? 'Q' : 'C'}${points.slice(1).join(' ')}`
        : `M${points.join(' L')}${closed ? ' Z' : ''}`;
      return {
        path,
        points: curve ? bezierSamples(points) : closed ? [...points, first] : points,
        arrowHead: head,
      };
    }
  }
}
