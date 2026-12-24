// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

// Rust checks these fields before either host can draw them. No paint value,
// path string, callback or URL from a program reaches a native SVG element.
export type Point = [number, number];
export type DrawingColor =
  | 'ink'
  | 'muted'
  | 'paper'
  | 'blue'
  | 'teal'
  | 'green'
  | 'gold'
  | 'orange'
  | 'red'
  | 'violet'
  | 'none';

type Paint = {
  color?: DrawingColor;
  fill?: DrawingColor;
  opacity?: number;
  strokeWidth?: number;
  dashed?: boolean;
};

type Geometry =
  | { type: 'circle'; cx: number; cy: number; r: number }
  | { type: 'ellipse'; cx: number; cy: number; rx: number; ry: number }
  | { type: 'rect'; x: number; y: number; width: number; height: number; radius?: number }
  | { type: 'line' | 'arrow'; from: Point; to: Point }
  | { type: 'dimension'; from: Point; to: Point; text: string }
  | { type: 'curve' | 'polyline'; points: Point[]; arrow?: boolean }
  | { type: 'polygon'; points: Point[] }
  | { type: 'arc'; cx: number; cy: number; r: number; start: number; end: number; arrow?: boolean };

export type DrawingShape = { label?: string; note?: string } & (
  | (Geometry & Paint)
  | {
      type: 'text';
      x: number;
      y: number;
      text: string;
      size?: number;
      color?: DrawingColor;
      anchor?: 'start' | 'middle' | 'end';
    }
  | { type: 'group'; shapes: DrawingShape[]; translate?: Point; rotate?: number; scale?: number }
);

export type Drawing = {
  type: 'Drawing';
  label: string;
  scene: { width: number; height: number; shapes: DrawingShape[] };
  select?: string;
  value?: string;
};

// Keep scientific colors independent of product branding. The hosting surface
// supplies its own neutrals, including the background for solid cutouts.
export const drawingColors = {
  light: {
    blue: '#3267BB',
    teal: '#087D74',
    green: '#408344',
    gold: '#B17A0C',
    orange: '#C5632B',
    red: '#BD4358',
    violet: '#7B56B3',
  },
  dark: {
    blue: '#8DBAFC',
    teal: '#5AD6C4',
    green: '#98D491',
    gold: '#F0C666',
    orange: '#FFAB76',
    red: '#FF92A7',
    violet: '#C2A3F6',
  },
} as const;
